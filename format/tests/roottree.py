"""Prototype TTree reader and writer on top of the general codec (spec §7). Pure Python, standard library only.

Reader: decodes the TTree object with rootobject.Codec, finds every branch's baskets (on disk via fBasketSeek, or
embedded in TBranch::fBaskets), slices entries (entry offsets, or fixed entry size) and decodes entries by
branch kind. Writer: builds a TTree object from schemas and writes baskets + tree through FileBuilder.
"""

import struct

import rootobject as ro
import rootspec_reference as ref
from rootfile_layout import parse_key

LEAF_FMT = {"TLeafB": "b", "TLeafS": "h", "TLeafI": "i", "TLeafL": "q", "TLeafF": "f", "TLeafD": "d",
            "TLeafO": "B", "TLeafG": "q"}


def deref(x):
    """A back-reference written inside a byte count is the same object (spec §4.3)."""
    return x.target if isinstance(x, ro.CountedRef) else x


def leaf_info(leaf):
    """(name, struct format or 'C', fLen, count-leaf object or None) for a TLeafX value."""
    base = leaf["TLeaf"]
    fmt = LEAF_FMT.get(leaf.cls, "C" if leaf.cls == "TLeafC" else None)
    if fmt and fmt != "C" and base["fIsUnsigned"]:
        fmt = fmt.upper()
    return base["TNamed"]["fName"], fmt, base["fLen"], deref(base["fLeafCount"])


class Branch:
    def __init__(self, obj, parent):
        self.obj, self.parent = obj, parent
        self.b = obj["TBranch"] if "TBranch" in obj.fields else obj
        self.name = self.b["TNamed"]["fName"]
        self.children = [Branch(x, self) for x in self.b["fBranches"]["items"]]
        self.element = obj.cls == "TBranchElement"

    def walk(self):
        yield self
        for c in self.children:
            yield from c.walk()


class TreeReader:
    def __init__(self, file_bytes, codec, tree_obj):
        self.d, self.codec, self.tree = file_bytes, codec, tree_obj
        self.branches = [Branch(x, None) for x in tree_obj["fBranches"]["items"]]
        self.by_leaf = {}
        for top in self.branches:
            for br in top.walk():
                for leaf in br.b["fLeaves"]["items"]:
                    self.by_leaf[id(leaf)] = br
        self._cache = {}

    def find(self, name):
        for top in self.branches:
            for br in top.walk():
                if br.name == name:
                    return br
        raise KeyError(name)

    # ------------------------------------------------------------------ baskets -> raw entries
    def raw_entries(self, br):
        """List of (buffer, start, end) for every entry of a branch, across on-disk and embedded baskets."""
        if id(br) in self._cache:
            return self._cache[id(br)]
        out = []
        b = br.b
        limit = getattr(self, "limit_entries", None)  # decode only entries < limit (whole baskets)
        n_disk = b["fWriteBasket"]
        if limit is not None:
            n_disk = next((i for i in range(b["fWriteBasket"]) if b["fBasketEntry"][i] >= limit), n_disk)
        for i in range(n_disk):
            seek = b["fBasketSeek"][i]
            if not seek:
                continue
            key, hdr, data, offs = ref.read_basket(self.d, seek)
            if offs is None and hdr["flag"] >= 80:  # kGenerateOffsetMap: offsets regenerated from the count leaf
                offs = self._generate_offsets(br, key.keylen, len(out), hdr["fNevBuf"])
            out += self._slice(data, key.keylen, hdr["fNevBuf"], hdr["fLast"], offs)
        if n_disk < b["fWriteBasket"]:
            out = out[:limit]
            self._cache[id(br)] = out
            return out
        for bk in b["fBaskets"]["items"]:
            if isinstance(bk, ro.Obj) and bk.cls == "TBasket" and "buffer" in bk.fields and bk["fNevBuf"]:
                offs = bk.fields.get("fEntryOffset")
                out += self._slice(bk["buffer"], bk["fKeylen"], bk["fNevBuf"], bk["fLast"], offs)
        self._cache[id(br)] = out
        return out

    def _generate_offsets(self, br, keylen, first, nev):
        """TLeaf::GenerateOffsetArrayBase: entry j starts after the previous entries, each fLenType * count bytes
        (+ a header of 0 bytes for TLeaf, 1 for TLeafElement), count read from the leaf's count leaf."""
        leaf = br.b["fLeaves"]["items"][0]
        cnt = deref(leaf["TLeaf"]["fLeafCount"])
        size = leaf["TLeaf"]["fLenType"]
        header = 1 if leaf.cls == "TLeafElement" else 0
        owner = self.by_leaf[id(cnt)]
        cname = cnt["TLeaf"]["TNamed"]["fName"]
        counts = [row[cname] for row in self._leaflist(owner)][first:first + nev]
        offs, pos = [], keylen
        for c in counts:
            offs.append(pos)
            pos += size * c + header
        return offs + [0]

    @staticmethod
    def _slice(data, keylen, nev, last, offs):
        if offs:  # absolute positions in (key header + payload); the trailing element is written as 0
            return [(data, offs[j], offs[j + 1] if j + 1 < nev else last) for j in range(nev)]
        if nev == 0:  # an empty basket
            return []
        size = (last - keylen) // nev
        return [(data, keylen + j * size, keylen + (j + 1) * size) for j in range(nev)]

    # ------------------------------------------------------------------ entry decoding by branch kind
    def values(self, name):
        """Per-entry values of a branch, given by name or as a Branch (names repeat across split branches)."""
        br = name if isinstance(name, Branch) else self.find(name)
        if not hasattr(self, "_vcache"):
            self._vcache = {}
        if id(br) not in self._vcache:
            self._vcache[id(br)] = self._values(br)
        return self._vcache[id(br)]

    def _values(self, br):
        name = br.name
        if br.obj.cls == "TBranchObject":
            return self._branch_object(br)
        if not br.element:
            return self._leaflist(br)
        o = br.obj
        ftype, stype, fid, cls = o["fType"], o["fStreamerType"], o["fID"], o["fClassName"]
        rows = []
        for i, (data, s, e) in enumerate(self.raw_entries(br)):
            if s == e and ftype not in (3, 4):  # an empty entry: the member's default (std::bitset members, spec
                if ftype in (31, 41):              # §7.4); in a split collection, n defaults (n is often 0)
                    rows.append([None] * self.values(self._count_branch(br))[i])
                else:
                    rows.append(None)
                continue
            r = ro.Reader(data, s)
            if ftype < 0 and ro.Codec.norm(cls) in ("string", "std::string", "TString"):  # the bare string
                v = r.tstring()
            elif ftype < 0:  # class with a custom Streamer: its full streamer output, [count][version] included
                v = self.codec.read_object(r, cls)
            elif ftype in (3, 4):  # count branch of a split TClonesArray / STL collection
                v = r.unpack("i")
            elif ftype in (31, 41):  # one member of every element of the parent collection
                n = self.values(self._count_branch(br))[i]
                v = self.member_group(r, br, n, i)
            elif ftype == 0 and fid in (-1, -2):  # unsplit top-level object or STL collection; a split top branch
                # (fID -2) usually has no data, but when its class has nothing to split it stores its members here
                v = self.top_object(r, cls, o["fClassVersion"])
            elif ftype == 1:  # a base-class branch: normally no data, else the base object, header included
                op = self._member_op(br)
                v = self.codec.read_object(r, op[1])
            elif ftype in (0, 2) and fid >= 0:  # one member of a split object
                op = self._member_op(br)
                v = self.codec.read_op(r, op, self._owner(br, op, i))
            else:
                raise NotImplementedError(f"branch {name}: fType {ftype}")
            if r.pos != e:
                raise ValueError(f"branch {name} entry {i}: decoded to {r.pos}, entry ends at {e}")
            rows.append(v)
        return rows

    def top_object(self, r, cls, class_version):
        """An unsplit branch: an STL collection keeps its [count][version] header; an object is its members only,
        WITHOUT its own header (the class version is TBranchElement::fClassVersion)."""
        head = ro.split_template_args(cls)[0]
        if head in ro.COLLECTIONS:  # same rules as an STL member (spec §6.5), member-wise included
            return self.codec.read_op(r, ("stl", "value", {"type": cls, "reps": 1}), ro.Obj(cls))
        obj = ro.Obj(cls, class_version, counted=False)
        for op in self.codec.ops_for(cls):
            obj.fields[op[1]] = self.codec.read_op(r, op, obj)
        return obj

    def _member_op(self, br):
        """The member a split branch holds. ROOT re-derives it on reading from the branch NAME (last component,
        array suffix removed), not from fID, which indexes the writer's in-memory element list (spec §7.4)."""
        o = br.obj
        ops = self.codec.ops_for(o["fClassName"])
        member = br.name.rsplit(".", 1)[-1].split("[", 1)[0]
        for op in ops:
            if op[1] == member:
                return op
        return ops[o["fID"]]

    def _count_branch(self, br):
        """The branch holding the element count of a split collection member: the one fBranchCount points to,
        else the nearest ancestor of fType 3/4 (spec §7.4)."""
        target = deref(br.obj["fBranchCount"])
        if isinstance(target, ro.Obj):
            for top in self.branches:
                for b in top.walk():
                    if b.obj is target:
                        return b
        p = br.parent
        while p is not None and not (p.element and p.obj["fType"] in (3, 4)):
            p = p.parent
        return p if p is not None else br.parent

    def _counter_branch(self, br, counter):
        """The sibling branch holding the counter member of a //[n] array in a split object or collection
        (spec §7.4): same parent, element name equal to the counter's name."""
        siblings = br.parent.children if br.parent is not None else self.branches
        for s in siblings:
            if s is not br and s.element and s.name.rsplit(".", 1)[-1] == counter:
                return s
        raise KeyError(counter)

    def _owner(self, br, op, i, k=None):
        """A stand-in for the object a split member belongs to, holding the counter value its //[n] needs."""
        owner = ro.Obj(br.obj["fClassName"])
        counter = op[2].get("counter") if len(op) > 2 and isinstance(op[2], dict) else None
        if counter:
            vals = self.values(self._counter_branch(br, counter))[i]
            owner.fields[counter] = vals[k] if k is not None else vals
        return owner

    def member_group(self, r, br, n, i=0):
        """Element members of a split collection: n consecutive encodings; a collection or string member has ONE
        [count][version] header for the entry, then n bodies (same rule as member-wise streaming, spec §6.5)."""
        o = br.obj
        op = self._member_op(br)
        if op[0] == "loop":  # one [count][version] for all n elements, then each element's objects
            v, counted, ck, end = r.header()
            items = []
            for k in range(n):
                cnt = self._owner(br, op, i, k).fields.get(op[2]["counter"], 0)
                items.append([self.codec.read_tagged(r) if op[2]["ptr"] else self.codec.read_object(r, op[2]["cls"])
                              for _ in range(cnt * op[2]["reps"])])
            if end is not None and r.pos != end:
                raise ValueError(f"split loop member {br.name}: decoder at {r.pos}, byte count says {end}")
            return items
        if op[0] in ("stl", "stdstring"):
            v, counted, ck, end = r.header()
            if op[0] == "stl" and v & ro.K_MEMBERWISE:  # member-wise: value-class version once, n bodies
                items = []
                if r.pos < end:
                    vver = r.unpack("h")
                    if vver <= 0:
                        r.unpack("I")
                    try:
                        vcls, flat = self.codec.value_program(op[2]["type"])
                    except LookupError:  # no TStreamerInfo written: fine as long as every collection is empty
                        vcls, flat = ro.split_template_args(op[2]["type"])[1][0], None
                    items = []
                    for _ in range(n):
                        if flat is None:
                            if r.unpack("i"):
                                raise LookupError(f"no TStreamerInfo for {vcls} and a non-empty collection")
                            items.append([])
                        else:
                            items.append(self.codec.read_mw_body(r, vcls, vver, flat, {}))
            else:
                items = [r.tstring() if op[0] == "stdstring" else self.codec.read_body(r, op[2]["type"])
                         for _ in range(n)]
            if end is not None and r.pos != end:
                raise ValueError(f"split collection member {br.name}: decoder at {r.pos}, byte count says {end}")
            return ro.Stl(v, items)
        return [self.codec.read_op(r, op, self._owner(br, op, i, k)) for k in range(n)]

    def _branch_object(self, br):
        """TBranchObject (old-style, BranchOld): one TLeafObject. Per entry: if the leaf's fVirtual is set, UInt8 n
        and n + 1 bytes of class name (NUL included); then the object's own Streamer output (spec §7.4)."""
        leaf = br.b["fLeaves"]["items"][0]
        if not br.b["fLeaves"]["items"] or leaf.cls != "TLeafObject":
            raise NotImplementedError("split TBranchObject")
        cls = leaf["TLeaf"]["TNamed"]["fTitle"]
        rows = []
        for i, (data, s, e) in enumerate(self.raw_entries(br)):
            r = ro.Reader(data, s)
            ecls = cls
            if leaf["fVirtual"]:
                n = r.unpack("B")
                ecls = r.raw(n + 1)[:-1].decode("latin-1")
            v = self.codec.read_object(r, ecls)
            if r.pos != e:
                raise ValueError(f"TBranchObject {br.name} entry {i}: decoded to {r.pos}, entry ends at {e}")
            rows.append(v)
        return rows

    def _leaflist(self, br):
        leaves = [leaf_info(l) for l in br.b["fLeaves"]["items"]]
        rows = []
        raw = self.raw_entries(br)
        counts = {}
        own = {id(l) for l in br.b["fLeaves"]["items"]}
        for name, fmt, ln, cnt in leaves:
            if cnt is not None and id(cnt) not in own:  # a count leaf of the same branch is read in the entry
                owner = self.by_leaf[id(cnt)]
                counts[name] = self._leaflist(owner)
        reduced = {}  # TLeafD32 / TLeafF16: Double32_t / Float16_t with the range of the leaf title (spec §7.4)
        for leaf in br.b["fLeaves"]["items"]:
            if leaf.cls in ("TLeafD32", "TLeafF16"):
                title = leaf["TLeaf"]["TNamed"]["fTitle"]
                letter = "d" if leaf.cls == "TLeafD32" else "f"
                if title.startswith(letter + "["):  # leaf version 1: "d[min,max,nbits]"
                    rng = title[1:]
                elif "/" + letter + "[" in title:  # version 2+: "name/d[min,max,nbits]"
                    rng = title[title.index("/" + letter + "[") + 2:]
                else:
                    rng = ""
                reduced[leaf["TLeaf"]["TNamed"]["fName"]] = (9 if leaf.cls == "TLeafD32" else 19, rng)
        for i, (data, s, e) in enumerate(raw):
            r = ro.Reader(data, s)
            row = {}
            for name, fmt, ln, cnt in leaves:
                if fmt == "C":
                    row[name] = r.tstring()
                    continue
                if name in reduced:
                    kind, rng = reduced[name]
                    n = (row[cnt["TLeaf"]["TNamed"]["fName"]] if id(cnt) in own else
                         counts[name][i][cnt["TLeaf"]["TNamed"]["fName"]]) * ln if cnt is not None else ln
                    vals = [self.codec.read_reduced(r, kind, rng) for _ in range(n)]
                    row[name] = vals if (cnt is not None or ln > 1) else vals[0]
                    continue
                n = (row[cnt["TLeaf"]["TNamed"]["fName"]] if id(cnt) in own else
                     counts[name][i][cnt["TLeaf"]["TNamed"]["fName"]]) * ln if cnt is not None else ln
                vals = [r.unpack(fmt) for _ in range(n)]
                row[name] = vals if (cnt is not None or ln > 1) else vals[0]
            if r.pos != e:
                raise ValueError(f"leaf-list {br.name} entry {i}: decoded to {r.pos}, entry ends at {e}")
            rows.append(row)
        return rows


# ================================================================================================ writer

LEAF_CLASS = {"B": ("TLeafB", "b", 1), "S": ("TLeafS", "h", 2), "I": ("TLeafI", "i", 4), "L": ("TLeafL", "q", 8),
              "F": ("TLeafF", "f", 4), "D": ("TLeafD", "d", 8), "O": ("TLeafO", "B", 1), "C": ("TLeafC", None, 1)}
MAX_BASKETS = 10


def _objarray(codec, items):
    arr = ro.default_object(codec, "TObjArray") if "TObjArray" in codec.schemas else None
    tobj = ro.default_object(codec, "TObject")
    return ro.Obj("TObjArray", 3, {"TObject": tobj, "fName": "", "fLowerBound": 0, "items": list(items)})


def _named(codec, name, title):
    n = ro.default_object(codec, "TNamed")
    n["fName"], n["fTitle"] = name, title
    return n


def _padded(values, fill=0):
    return list(values) + [fill] * (MAX_BASKETS - len(values))


class TreeWriter:
    """Builds a TTree from schemas (a TStreamerInfo snapshot) and writes it with FileBuilder.

    columns: list of dicts
      {"name": "x", "type": "F"}                       one value per entry (types B S I L F D O C)
      {"name": "arr", "type": "F", "count": "n"}       variable array arr[n]/F, n being an earlier I column
      {"name": "vf", "type": "vector<float>"}          a std::vector<float> TBranchElement (object-wise STL entry)
    values: dict column name -> list of per-entry values."""

    def __init__(self, codec, builder, name, title):
        self.codec, self.fb, self.name, self.title = codec, builder, name, title

    def _branch_base(self, bname, btitle, eol, info, nentries, split=0):
        c = self.codec
        b = ro.default_object(c, "TBranch")
        b["TNamed"] = _named(c, bname, btitle)
        b["TAttFill"]["fFillColor"], b["TAttFill"]["fFillStyle"] = 0, 1001
        b["fCompress"], b["fBasketSize"], b["fEntryOffsetLen"] = self.fb.compress, 32000, eol
        b["fWriteBasket"], b["fEntryNumber"], b["fMaxBaskets"] = 1, nentries, MAX_BASKETS
        b["fSplitLevel"], b["fEntries"], b["fFirstEntry"] = split, nentries, 0
        b["fTotBytes"], b["fZipBytes"] = info["keylen"] + info["objlen"], info["nbytes"]
        b["fBranches"], b["fBaskets"] = _objarray(c, []), _objarray(c, [])
        b["fBasketBytes"] = _padded([info["nbytes"]])
        b["fBasketEntry"] = _padded([0, nentries])
        b["fBasketSeek"] = _padded([info["seek"]])
        b["fFileName"] = ""
        return b

    def _leaf(self, cls, name, title, length, lentype, count=None, minimum=0, maximum=0):
        c = self.codec
        leaf = ro.default_object(c, cls)
        base = leaf["TLeaf"]
        base["TNamed"] = _named(c, name, title)
        base["fLen"], base["fLenType"], base["fOffset"] = length, lentype, 0
        base["fIsRange"], base["fIsUnsigned"], base["fLeafCount"] = 0, 0, count
        if "fMinimum" in leaf.fields:
            leaf["fMinimum"], leaf["fMaximum"] = minimum, maximum
        return leaf

    def write(self, columns, values, compress_info=None):
        c, nentries = self.codec, len(values[columns[0]["name"]])
        branches, leaves, leaf_by_name = [], [], {}
        tot = zipb = 0
        for col in columns:
            name, typ = col["name"], col["type"]
            data, offsets = bytearray(), []
            if typ == "vector<float>":
                for v in values[name]:
                    offsets.append(len(data))
                    body = struct.pack(">h", ro.STL_WRAPPER_VERSION) + struct.pack(">i", len(v)) + \
                        b"".join(struct.pack(">f", x) for x in v)
                    data += struct.pack(">I", len(body) | ro.K_BYTECOUNT_MASK) + body
                info = self.fb.add_basket(name, self.name, data, nentries, 1000, offsets)
                be = ro.default_object(c, "TBranchElement")
                be["TBranch"] = self._branch_base(name, name, 1000, info, nentries, split=99)
                be["fClassName"], be["fParentName"], be["fClonesName"] = "vector<float>", "", ""
                be["fCheckSum"], be["fClassVersion"] = 0, 6  # ROOT writes the collection TClass version (6)
                be["fID"], be["fType"], be["fStreamerType"], be["fMaximum"] = -1, 0, -1, 0
                leaf = self._leaf("TLeafElement", name, name, 1, 0)
                leaf["fID"], leaf["fType"] = -1, -1
                be["TBranch"]["fLeaves"] = _objarray(c, [leaf])
                branches.append(be)
            else:
                cls, fmt, size = LEAF_CLASS[typ]
                count = leaf_by_name.get(col.get("count"))
                variable = typ == "C" or count is not None
                maxlen = 0
                for v in values[name]:
                    offsets.append(len(data))
                    if typ == "C":
                        raw = v.encode("latin-1")
                        data += (bytes([len(raw)]) if len(raw) < 255 else b"\xff" + struct.pack(">i", len(raw))) + raw
                        maxlen = max(maxlen, len(raw) + 1)
                    elif count is not None:
                        data += b"".join(struct.pack(">" + fmt, x) for x in v)
                    else:
                        data += struct.pack(">" + fmt, v)
                eol = 1000 if variable else 0
                info = self.fb.add_basket(name, self.name, data, nentries, eol if variable else size,
                                          offsets if variable else None)
                title = f"{name}[{col['count']}]/{typ}" if count is not None else f"{name}/{typ}"
                if typ == "C":
                    leaf = self._leaf(cls, name, name, maxlen, 1, minimum=0, maximum=maxlen)
                elif count is not None:
                    leaf = self._leaf(cls, name, f"{name}[{col['count']}]", 1, size, count=count)
                else:
                    vals = values[name]
                    leaf = self._leaf(cls, name, name, 1, size, minimum=min(vals) if typ != "O" else 0,
                                      maximum=max(vals) if typ != "O" else 0)
                if any(col2.get("count") == name for col2 in columns):  # a count leaf: range is used to size arrays
                    leaf["TLeaf"]["fIsRange"] = 1
                leaf_by_name[name] = leaf
                b = self._branch_base(name, title, eol, info, nentries)
                b["fLeaves"] = _objarray(c, [leaf])
                branches.append(b)
            leaves.append(leaf)
            tot += info["keylen"] + info["objlen"]
            zipb += info["nbytes"]
        t = ro.default_object(c, "TTree")
        t["TNamed"] = _named(c, self.name, self.title)
        t["TAttLine"]["fLineColor"], t["TAttLine"]["fLineStyle"], t["TAttLine"]["fLineWidth"] = 602, 1, 1
        t["TAttFill"]["fFillColor"], t["TAttFill"]["fFillStyle"] = 0, 1001
        t["TAttMarker"]["fMarkerColor"], t["TAttMarker"]["fMarkerStyle"], t["TAttMarker"]["fMarkerSize"] = 1, 1, 1.0
        t["fEntries"], t["fTotBytes"], t["fZipBytes"], t["fWeight"] = nentries, tot, zipb, 1.0
        t["fScanField"], t["fDefaultEntryOffsetLen"] = 25, 1000
        t["fMaxEntries"] = t["fMaxEntryLoop"] = 1000000000000
        t["fAutoSave"], t["fAutoFlush"], t["fEstimate"] = -300000000, -30000000, 1000000
        t["fBranches"], t["fLeaves"] = _objarray(c, branches), _objarray(c, leaves)
        keylen = self.fb.keylen_for("TTree", self.name, self.title)
        payload = ro.write_key_object(c, t, keylen)
        self.fb.add_key("TTree", self.name, self.title, payload)
        return t
