"""Prototype of the general object codec of docs/root-file-format-spec.md §14 ("General object codec").

One interpreter, two directions: a schema (normalised TStreamerInfo) is compiled into an op list that both the
reader and the writer execute; classes whose Streamer is hand-written are handled by a codec registry; anything
neither can handle is kept as Opaque bytes, so that reading then writing is byte-identical.

Pure Python, standard library only. Big-endian classic ROOT serialization (spec §4-§6).
"""

import struct

from rootspec_reference import _parse_range, split_template_args

K_BYTECOUNT_MASK = 0x40000000
K_NEW_CLASS_TAG = 0xFFFFFFFF
K_CLASS_MASK = 0x80000000
K_MAP_OFFSET = 2
K_MEMBERWISE = 0x4000
K_IS_REFERENCED = 0x10
K_BYPASS_STREAMER = 0x1000  # TClonesArray::kBypassStreamer
TOP_LEVEL_OFFSET = 1  # TKey maps the top-level object at offset 1 (TBufferIO::MapObject default)


# ============================================================================================ value model

class Obj:
    """A decoded object: class name, header (version, byte count present, foreign checksum) and fields.
    Fields of hand-written classes use the names documented in spec Appendix A.2."""

    __slots__ = ("cls", "version", "counted", "checksum", "fields", "repeat_class_tag", "class_tag_word")

    def __init__(self, cls, version=1, fields=None, counted=True, checksum=None):
        self.cls, self.version, self.counted, self.checksum = cls, version, counted, checksum
        self.fields = {} if fields is None else fields
        self.repeat_class_tag = False
        self.class_tag_word = None

    def __getitem__(self, k):
        return self.fields[k]

    def __setitem__(self, k, v):
        self.fields[k] = v

    def __repr__(self):
        return f"Obj({self.cls} v{self.version}, {list(self.fields)[:6]}...)"


class Opaque:
    """Bytes the codec cannot interpret, kept verbatim. Position-dependent if they contain back-references."""

    __slots__ = ("cls", "raw", "reason")

    def __init__(self, cls, raw, reason):
        self.cls, self.raw, self.reason = cls, bytes(raw), reason

    def __repr__(self):
        return f"Opaque({self.cls}, {len(self.raw)} bytes: {self.reason})"


class CountedRef:
    """A back-reference written inside a byte count ([0x40000004][tag]): legal, written by some non-ROOT
    writers, and kept as such for byte-identical round trips (spec §4.3)."""

    __slots__ = ("target", "tag")

    def __init__(self, target, tag):
        self.target, self.tag = target, tag


class Unresolved:
    """A back-reference to an object the reader could not see (it is inside Opaque bytes)."""

    __slots__ = ("tag",)

    def __init__(self, tag):
        self.tag = tag


class Stl:
    """An STL member: the wrapper version (needed for byte-identical rewrite) and its items.

    items: the collection's items (a list; for maps and vectors of pairs, (first, second) tuples), a list of
    such lists for fixed arrays of collections, or the string for a std::string member.
    mw: None for object-wise storage; for member-wise storage (spec §6.5) a dict with the value class name and
    its on-file version and checksum. Setting mw to None (or adding one) switches the encoding on write."""

    __slots__ = ("version", "items", "mw", "pair_meta", "mw_type")

    def __init__(self, version, items, mw=None, pair_meta=None, mw_type=None):
        self.version, self.items, self.mw = version, items, mw
        self.mw_type = mw_type  # collection type name, set for top-level STL objects (no header)
        # For object-wise collections of pair<K,V> (not maps): the per-element object header ROOT writes
        # (version, foreign checksum) and the wrapper versions of string/collection members (spec §6.5).
        self.pair_meta = pair_meta


# Raw reduced-precision values: ("f", float32) | ("u", uint32) | ("t", exponent, mantissa)


# ============================================================================================ byte streams

class Loop:
    """A TStreamerLoop member (type 501): one [count][version] wrapper around n objects or n tagged pointers."""

    def __init__(self, version, items):
        self.version, self.items = version, items

    def __repr__(self):
        return f"Loop(v{self.version}, {len(self.items)} items)"


class Reader:
    def __init__(self, data: bytes, pos: int):
        self.data, self.pos = data, pos
        self.objects = {}  # map offset -> object
        self.classes = {}  # map offset -> class name
        self.notes = []

    def unpack(self, fmt):
        v = struct.unpack_from(">" + fmt, self.data, self.pos)
        self.pos += struct.calcsize(">" + fmt)
        return v[0] if len(v) == 1 else v

    def raw(self, n):
        b = self.data[self.pos:self.pos + n]
        if len(b) != n:
            raise ValueError("read past end of buffer")
        self.pos += n
        return b

    def tstring(self):
        n = self.unpack("B")
        if n == 255:
            n = self.unpack("i")
        return self.raw(n).decode("latin-1")

    def cstring(self):
        end = self.data.index(b"\0", self.pos)
        s = self.data[self.pos:end].decode("latin-1")
        self.pos = end + 1
        return s

    def header(self):
        """-> (version, counted, checksum, end)."""
        start = self.pos
        w = self.unpack("I")
        if w & K_BYTECOUNT_MASK:
            end = start + 4 + (w & ~K_BYTECOUNT_MASK)
            counted = True
        else:
            self.pos = start
            end, counted = None, False
        v = self.unpack("h")
        checksum = None
        if v <= 0 and counted and end - start - 4 >= 6:
            checksum = self.unpack("I")
        return v, counted, checksum, end


class Writer:
    def __init__(self, origin: int):
        self.buf = bytearray()
        self.origin = origin  # absolute position of buf[0] in (key header + payload)
        self.objects = {}  # id(obj) -> map offset
        self.classes = {}  # class name -> map offset
        self.opaque_spans = set()  # map offsets of class tags inside opaque bytes written verbatim

    @property
    def pos(self):
        return self.origin + len(self.buf)

    def pack(self, fmt, *v):
        self.buf += struct.pack(">" + fmt, *v)

    def tstring(self, s):
        b = s.encode("latin-1")
        if len(b) < 255:
            self.pack("B", len(b))
        else:
            self.pack("B", 255)
            self.pack("i", len(b))
        self.buf += b

    def begin(self, version, counted=True, checksum=None):
        mark = len(self.buf) if counted else None
        if counted:
            self.buf += b"\0\0\0\0"
        self.pack("h", version)
        if checksum is not None:
            self.pack("I", checksum)
        return mark

    def end(self, mark):
        if mark is not None:
            n = len(self.buf) - mark - 4
            struct.pack_into(">I", self.buf, mark, n | K_BYTECOUNT_MASK)


# ============================================================================================ schema

BASIC_FMT = {1: "b", 2: "h", 3: "i", 4: "q", 5: "f", 6: "i", 8: "d", 11: "B", 12: "H", 13: "I", 14: "Q",
             15: "I", 16: "q", 17: "Q", 18: "B"}  # bool kept as its raw byte: ROOT may write uninitialised bools
NAME_FMT = {
    "char": "b", "Char_t": "b", "unsigned char": "B", "UChar_t": "B", "short": "h", "Short_t": "h",
    "unsigned short": "H", "UShort_t": "H", "int": "i", "Int_t": "i", "unsigned int": "I", "UInt_t": "I",
    "long": "q", "Long_t": "q", "unsigned long": "Q", "ULong_t": "Q", "long long": "q", "Long64_t": "q",
    "unsigned long long": "Q", "ULong64_t": "Q", "float": "f", "Float_t": "f", "double": "d", "Double_t": "d",
    "bool": "B", "Bool_t": "B", "Double32_t": "f", "Float16_t": "f"}
# Hand-written Streamer layouts of spec A.2, as step lists (ROOT v6-42-00 sources cited in the spec).
HAND_LAYOUTS = {
    "TCanvas": [("hdr",), ("obj", "TPad", "TPad"), ("s", "fDISPLAY"), ("p", "fDoubleBuffer", "i"),
                ("p", "fRetained", "B"), ("p", "fXsizeUser", "f"), ("p", "fYsizeUser", "f"),
                ("p", "fXsizeReal", "f"), ("p", "fYsizeReal", "f"), ("p", "fWindowTopX", "i"),
                ("p", "fWindowTopY", "i"), ("p", "fWindowWidth", "I"), ("p", "fWindowHeight", "I"),
                ("p", "fCw", "I"), ("p", "fCh", "I"), ("obj", "fCatt", "TAttCanvas"), ("p", "kMoveOpaque", "B"),
                ("p", "kResizeOpaque", "B"), ("p", "fHighLightColor", "h"), ("p", "fBatch", "B"),
                ("p", "kShowEventStatus", "B"), ("p", "kAutoExec", "B"), ("p", "kMenuBar", "B")],
    "RooRealVar": [("hdr",), ("obj", "RooAbsRealLValue", "RooAbsRealLValue"), ("p", "_error", "d"),
                   ("p", "_asymErrLo", "d"), ("p", "_asymErrHi", "d"), ("t", "_binning"),
                   ("obj", "_sharedProp", "RooRealVarSharedProperties")],
    "RooLinkedList": [("hdr",), ("tobject", "TObject"), ("tagged_list", "items"), ("s", "_name")],
    "RooRefArray": [("hdr",), ("obj", "TRefArray", "TRefArray")],
    "TQObject": [],  # TQObject::Streamer reads and writes nothing: zero bytes, even as a base class
    "TChainElement": [("hdr",), ("obj", "TNamed", "TNamed"), ("p", "fEntries", "q"), ("p", "fNPackets", "i"),
                      ("p", "fPacketSize", "i"), ("p", "fStatus", "i")],  # old-style streamer, no TStreamerInfo
    "TTreeIndex": [("hdr",), ("obj", "TVirtualIndex", "TVirtualIndex"), ("s", "fMajorName"), ("s", "fMinorName"),
                   ("p", "fN", "q"), ("arr", "fIndexValues", "q", "fN"), ("arr", "fIndexValuesMinor", "q", "fN"),
                   ("arr", "fIndex", "q", "fN")],
    "RooWorkspace::CodeRepo": [("hdr",), ("tstring_map", "_fmap", 4), ("tstring_map", "_c2fmap", 3),
                               ("tstring_map", "_ehmap", 3)],
}

ARRAY_FMT = {"TArrayC": "b", "TArrayS": "h", "TArrayI": "i", "TArrayL": "q", "TArrayL64": "q", "TArrayF": "f",
             "TArrayD": "d"}
COLLECTIONS = {"vector", "list", "deque", "bitset", "set", "multiset", "unordered_set", "unordered_multiset", "map", "multimap",
               "unordered_map", "unordered_multimap", "forward_list", "ROOT::VecOps::RVec", "RVec"}


def compile_schema(info: Obj):
    """TStreamerInfo value -> list of ops (kind, name, params). Normalises ROOT's on-disk quirks (spec §5.3)."""
    ops = []
    for el in info["elements"]["items"]:
        e, sub = el.fields, el.cls
        base = e["_base"].fields
        name, t, tn, alen = base["fName"], base["fType"], base["fTypeName"].strip(), base["fArrayLength"]
        title = base["fTitle"]
        if sub == "TStreamerBase":
            ops.append(("base", name, {}))
        elif sub in ("TStreamerSTL", "TStreamerSTLstring") or t in (300, 320, 71, 91, 365):
            if tn in ("string", "std::string") or t == 365:
                ops.append(("stdstring", name, {"reps": max(1, alen)}))
            else:  # kSTL and kSTLp (pointer to a container) have the same bytes: no pointer tag (spec §6.5)
                ops.append(("stl", name, {"type": tn.rstrip("*").strip(), "reps": max(1, alen)}))
        elif t == 7 and alen == 0:  # kCharStar: Int32 length + bytes, no terminator (0 for a null pointer)
            ops.append(("charstar", name, {}))
        elif t == 15 and alen == 0:  # kBits (TObject::fBits): + UInt16 pidf when kIsReferenced is set (spec §6.2)
            ops.append(("bits", name, {}))
        elif t in BASIC_FMT and alen == 0:
            ops.append(("prim", name, {"fmt": BASIC_FMT[t]}))
        elif t in (9, 19) and alen == 0:
            ops.append(("reduced", name, {"kind": t, "title": title, "n": 0}))
        elif 20 < t < 40:
            if t - 20 in (9, 19):
                ops.append(("reduced", name, {"kind": t - 20, "title": title, "n": alen}))
            else:
                ops.append(("fixed", name, {"fmt": BASIC_FMT[t - 20], "n": alen}))
        elif 40 < t < 60:
            ops.append(("counted", name, {"elem": t - 40, "title": title, "counter": e.get("fCountName"),
                                          "reps": max(1, alen)}))
        elif t == 65 and alen == 0:
            ops.append(("tstring", name, {}))
        elif t == 66:
            ops.append(("tobject", name, {}))
        elif t == 67:
            ops.append(("inline", name, {"cls": "TNamed", "n": 0}))
        elif t in (85, 86, 87):
            ops.append(("wrapped_array", name, {"kind": t, "n": alen}))
        elif t in (61, 62, 81, 82):
            ops.append(("inline", name, {"cls": tn, "n": alen if t > 80 else 0}))
        elif t in (63, 68, 83, 88):
            ops.append(("inline", name, {"cls": tn.rstrip("*").strip(), "n": alen if t > 80 else 0}))
        elif t in (64, 69, 84, 89):
            ops.append(("tagged", name, {"n": alen if t > 80 else 0}))
        elif t == 70:
            ops.append(("novt", name, {"cls": tn.rstrip("*").strip()}))
        elif t == 501:  # TStreamerLoop: T* a; //[n]  or  T** a; //[n]  (spec §6.4)
            ops.append(("loop", name, {"cls": tn.rstrip("*").strip(), "ptr": tn.endswith("**"),
                                       "counter": e.get("fCountName"), "reps": max(1, alen)}))
        elif t == 500:
            ops.append(("custom", name, {"type": tn}))
        else:
            raise NotImplementedError(f"element type {t} ({sub} {tn} {name})")
    return ops


def lookup(obj, name):
    """Find a member value in obj or (recursively) in its base-class sub-objects (counters can live in bases)."""
    if name in obj.fields:
        return obj.fields[name]
    for v in obj.fields.values():
        if isinstance(v, Obj) and v.cls != "TObject":
            try:
                return lookup(v, name)
            except KeyError:
                pass
    raise KeyError(name)


# ============================================================================================ the codec

class Codec:
    """Reads and writes any object given the schemas (TStreamerInfo values) of a file or a bundled snapshot."""

    def __init__(self, infos=()):
        self.schemas, self.ops, self.scalar_types = {}, {}, {}
        for info in infos:
            self.add_schema(info)
        self.hand = {  # class -> (read(r, version-header-already-read?), write)
            "TObject": (self._r_tobject, self._w_tobject),
            "TNamed": (self._r_tnamed, self._w_tnamed),
            "TObjString": (self._r_tobjstring, self._w_tobjstring),
            "TList": (self._r_tlist, self._w_tlist),
            "THashList": (self._r_tlist, self._w_tlist),
            "TObjArray": (self._r_tobjarray, self._w_tobjarray),
            "TClonesArray": (self._r_clones, self._w_clones),
            "TMap": (self._r_tmap, self._w_tmap),
            "TRefArray": (self._r_refarray, self._w_refarray),
            "TString": (lambda r, c: Obj("TString", 0, {"value": r.tstring()}, counted=False),
                        lambda w, o: w.tstring(o["value"])),  # TString::Streamer: the bare form, no header
            "TDatime": (lambda r, c: Obj("TDatime", 0, {"fDatime": r.unpack("I")}, counted=False),
                        lambda w, o: w.pack("I", o["fDatime"])),
            "TStreamerInfo": (self._r_streamerinfo, self._w_streamerinfo),
            "ROOT::RNTuple": (self._r_anchor, self._w_anchor),
            "TRef": (self._r_tref, self._w_tref),
            "TBasket": (self._r_basket, self._w_basket),
        }
        for cls, fmt in ARRAY_FMT.items():
            self.hand[cls] = ((lambda c, f: lambda r, _: Obj(c, 0, {"values": [r.unpack(f) for _ in range(r.unpack("i"))]},
                                                             counted=False))(cls, fmt),
                              (lambda f: lambda w, o: (w.pack("i", len(o["values"])),
                                                       [w.pack(f, x) for x in o["values"]]))(fmt))
        for cls in ELEMENT_EXTRAS:
            self.hand[cls] = (self._r_element(cls), self._w_element(cls))
        for cls, steps in HAND_LAYOUTS.items():
            self.hand[cls] = ((lambda c, st: lambda r, _: self._r_steps(r, c, st))(cls, steps),
                              (lambda st: lambda w, o: self._w_steps(w, o, st))(steps))
        for cls in ("TMatrixTSym<double>", "TMatrixTSym<float>"):
            self.hand[cls] = (self._r_matrix_sym, self._w_matrix_sym)

    # ---------------------------------------------------------------- hand-written layouts (spec A.2)
    def _r_steps(self, r, cls, steps):
        obj, end = Obj(cls, 0, {}, counted=False), None
        for st in steps:
            k, name = st[0], st[1] if len(st) > 1 else None
            if k == "hdr":
                obj.version, obj.counted, obj.checksum, end = r.header()
            elif k == "obj":
                obj.fields[name] = self.read_object(r, st[2])
            elif k == "tobject":
                obj.fields[name] = self._r_tobject(r, 0)
            elif k == "p":
                obj.fields[name] = r.unpack(st[2])
            elif k == "s":
                obj.fields[name] = r.tstring()
            elif k == "t":
                obj.fields[name] = self.read_tagged(r)
            elif k == "tagged_list":
                obj.fields[name] = [self.read_tagged(r) for _ in range(r.unpack("i"))]
            elif k == "arr":  # st[3] = the member holding the length, read earlier
                obj.fields[name] = [r.unpack(st[2]) for _ in range(obj.fields[st[3]])]
            elif k == "tstring_map":
                obj.fields[name] = [[r.tstring() for _ in range(st[2])] for _ in range(r.unpack("I"))]
        if end is not None and r.pos != end:
            raise ValueError(f"{cls}: byte count says {end}, decoder at {r.pos}")
        return obj

    def _w_steps(self, w, o, steps):
        mark = None
        for st in steps:
            k, name = st[0], st[1] if len(st) > 1 else None
            if k == "hdr":
                mark = w.begin(o.version, o.counted, o.checksum)
            elif k == "obj":
                self.write_object(w, o[name])
            elif k == "tobject":
                self._w_tobject(w, o[name])
            elif k == "p":
                w.pack(st[2], o[name])
            elif k == "s":
                w.tstring(o[name])
            elif k == "t":
                self.write_tagged(w, o[name])
            elif k == "tagged_list":
                w.pack("i", len(o[name]))
                for x in o[name]:
                    self.write_tagged(w, x)
            elif k == "arr":
                for x in o[name]:
                    w.pack(st[2], x)
            elif k == "tstring_map":
                w.pack("I", len(o[name]))
                for row in o[name]:
                    for x in row:
                        w.tstring(x)
        if mark is not None:
            w.end(mark)

    def _r_matrix_sym(self, r, cls):
        """TMatrixTSym<T>::Streamer: the TMatrixTBase<T> class buffer (with its own header), then the upper
        triangle row by row: row i holds fNcols - i values. No header of its own."""
        elem = split_template_args(cls)[1][0] if split_template_args(cls)[1] else "double"
        base = self.read_object(r, f"TMatrixTBase<{elem}>")
        fmt = "d" if elem == "double" else "f"
        rows = [[r.unpack(fmt) for _ in range(base["fNcols"] - i)] for i in range(base["fNrows"])]
        return Obj(cls, base.version, {"TMatrixTBase": base, "upper": rows}, counted=False)

    def _w_matrix_sym(self, w, o):
        self.write_object(w, o["TMatrixTBase"])
        fmt = "d" if "double" in o.cls else "f"
        for row in o["upper"]:
            for x in row:
                w.pack(fmt, x)

    written = None  # set of class names serialized through schemas since reset_written() (spec A.4 closure)

    def reset_written(self):
        self.written = set()

    def add_schema(self, info: Obj):
        self.schemas[info["fName"]] = info
        self.ops.pop(info["fName"], None)
        # Enums have no TStreamerInfo. A collection of an enum is recognised by its TStreamerSTL fCtype, the
        # basic type the values are stored as (spec §6.5): remember it for that value type name.
        for el in info["elements"]["items"] if "elements" in info.fields else []:
            if el.cls == "TStreamerSTL" and el.fields.get("fCtype") in BASIC_FMT:
                args = split_template_args(el["_base"]["fTypeName"].strip())[1]
                if len(args) == 1 and args[0].strip() not in NAME_FMT:
                    self.scalar_types[args[0].strip()] = BASIC_FMT[el["fCtype"]]

    def ops_for(self, cls):
        if cls not in self.ops:
            self.ops[cls] = compile_schema(self.schemas[cls])
        return self.ops[cls]

    # ---------------------------------------------------------------- objects with their own header
    def read_object(self, r: Reader, cls: str, end_hint=None, holder=None):
        cls = cls.strip()
        start = r.pos
        if cls in ("string", "std::string"):  # a top-level std::string: the TString form, no header (spec A.2)
            return Obj("string", 0, {"value": r.tstring()}, counted=False)
        if split_template_args(cls)[0] in COLLECTIONS and cls not in self.schemas:
            # a top-level STL object (WriteObjectAny): the collection body only, no header (spec A.2)
            meta = {}
            items = self.read_body(r, cls, meta)
            return Stl(None, items, None, meta or None, cls)
        try:
            if cls in self.hand:
                obj = self.hand[cls][0](r, cls)
                if holder is not None and isinstance(obj, Obj):
                    holder.cls, holder.version, holder.counted, holder.checksum = obj.cls, obj.version, obj.counted, obj.checksum
                    holder.fields.update(obj.fields)
                    obj = holder
                return obj
            if cls not in self.schemas:
                raise LookupError(f"no TStreamerInfo and no hand-written codec for {cls}")
            v, counted, checksum, end = r.header()
            obj = holder if holder is not None else Obj(cls)
            obj.cls, obj.version, obj.counted, obj.checksum = cls, v, counted, checksum
            for op in self.ops_for(cls):
                obj.fields[op[1]] = self.read_op(r, op, obj)
            if end is not None and r.pos != end:
                raise ValueError(f"byte count says {end}, decoder at {r.pos}")
            return obj
        except (ValueError, LookupError, NotImplementedError, KeyError, struct.error, IndexError) as err:
            # Fallback (spec §14.4): keep the object's bytes verbatim, delimited by its byte count.
            r.pos = start
            w = r.unpack("I")
            if w & K_BYTECOUNT_MASK:
                end = start + 4 + (w & ~K_BYTECOUNT_MASK)
            elif end_hint is not None:
                end = end_hint
            else:
                raise ValueError(f"{cls}: cannot decode ({err}) and no byte count to skip it") from err
            r.pos = start
            r.notes.append(f"{cls}: kept opaque ({type(err).__name__}: {str(err)[:80]})")
            return Opaque(cls, r.raw(end - start), f"{type(err).__name__}: {err}")

    def write_object(self, w: Writer, obj):
        if isinstance(obj, Obj) and obj.cls == "string" and "value" in obj.fields and len(obj.fields) == 1:
            w.tstring(obj["value"])
            return
        if isinstance(obj, Stl):  # top-level STL object: body only
            self.write_body(w, obj.mw_type, obj.items, obj.pair_meta)
            return
        if isinstance(obj, Opaque):
            # classes introduced inside these bytes stay at the same map offsets (spec §4.3): remember them
            start = w.pos
            raw, i = obj.raw, 0
            while True:
                i = raw.find(b"\xff\xff\xff\xff", i)
                if i < 0:
                    break
                w.opaque_spans.add(start + i + K_MAP_OFFSET)
                i += 4
            w.buf += obj.raw
            return
        if obj.cls in self.hand:
            self.hand[obj.cls][1](w, obj)
            return
        if self.written is not None:
            self.written.add(obj.cls)
        mark = w.begin(obj.version, obj.counted, obj.checksum)
        for op in self.ops_for(obj.cls):
            self.write_op(w, op, obj)
        w.end(mark)

    # ---------------------------------------------------------------- tagged pointers (§4.3)
    def read_tagged(self, r: Reader):
        start = r.pos
        word = r.unpack("I")
        if word == 0:
            return None
        if not (word & K_BYTECOUNT_MASK) or word == K_NEW_CLASS_TAG:
            tag, end = word, None
        else:
            end = start + 4 + (word & ~K_BYTECOUNT_MASK)
            tag_pos = r.pos
            tag = r.unpack("I")
        if not (tag & K_CLASS_MASK):
            target = r.objects[tag] if tag in r.objects else Unresolved(tag)
            if end is not None:  # a reference inside a byte count
                return CountedRef(target, tag)
            return target
        repeated = False
        if tag == K_NEW_CLASS_TAG:
            cls = r.cstring()
            repeated = cls in r.classes.values()  # some writers (not ROOT) introduce a class name again
            r.classes[tag_pos + K_MAP_OFFSET] = cls
        else:
            idx = tag & ~K_CLASS_MASK
            if idx not in r.classes:  # introduced inside skipped content: the name follows that tag (spec §4.3)
                save, r.pos = r.pos, idx - K_MAP_OFFSET + 4
                r.classes[idx] = r.cstring()
                r.pos = save
            cls = r.classes[idx]
        holder = Obj(cls)
        if repeated:
            holder.repeat_class_tag = True
        if tag != K_NEW_CLASS_TAG:
            holder.class_tag_word = tag  # a reference: reproduced as-is if the writer never saw the class
        r.objects[start + K_MAP_OFFSET] = holder  # registered before its content (self/parent references)
        obj = self.read_object(r, cls, end_hint=end, holder=holder)
        if not isinstance(obj, Obj):
            r.objects[start + K_MAP_OFFSET] = obj
        if end is not None and r.pos != end:
            raise ValueError(f"tagged {cls}: byte count says {end}, decoder at {r.pos}")
        return obj

    def write_tagged(self, w: Writer, obj):
        if obj is None:
            w.pack("I", 0)
            return
        if isinstance(obj, CountedRef):
            w.pack("I", 4 | K_BYTECOUNT_MASK)
            target = obj.target
            w.pack("I", w.objects[id(target)] if not isinstance(target, Unresolved) and id(target) in w.objects
                   else obj.tag)
            return
        if isinstance(obj, Unresolved):
            w.pack("I", obj.tag)
            return
        if id(obj) in w.objects:
            w.pack("I", w.objects[id(obj)])
            return
        mark = len(w.buf)
        cnt_pos = w.pos
        w.buf += b"\0\0\0\0"
        if obj.cls in w.classes and not getattr(obj, "repeat_class_tag", False):
            w.pack("I", w.classes[obj.cls] | K_CLASS_MASK)
        elif obj.cls not in w.classes and getattr(obj, "class_tag_word", None) and \
                (obj.class_tag_word & ~K_CLASS_MASK) in w.opaque_spans:
            # the class was introduced inside content kept opaque: the original reference is still valid
            w.pack("I", obj.class_tag_word)
        else:
            w.classes[obj.cls] = w.pos + K_MAP_OFFSET
            w.pack("I", K_NEW_CLASS_TAG)
            w.buf += obj.cls.encode("latin-1") + b"\0"
        w.objects[id(obj)] = cnt_pos + K_MAP_OFFSET
        self.write_object(w, obj)
        w.end(mark)

    # ---------------------------------------------------------------- member ops (§6)
    def read_op(self, r, op, owner):
        kind, name, p = op
        if kind == "base":
            return self.read_object(r, name)
        if kind == "prim":
            return r.unpack(p["fmt"])
        if kind == "fixed":
            return [r.unpack(p["fmt"]) for _ in range(p["n"])]
        if kind == "reduced":
            vals = [self.read_reduced(r, p["kind"], p["title"]) for _ in range(max(1, p["n"]))]
            return vals if p["n"] else vals[0]
        if kind == "counted":
            if r.unpack("B") == 0:
                return None
            n = lookup(owner, p["counter"])
            out = []
            for _ in range(p["reps"] * n):
                out.append(self.read_reduced(r, p["elem"], p["title"]) if p["elem"] in (9, 19)
                           else r.unpack(BASIC_FMT[p["elem"]]))
            return out
        if kind == "tstring":
            return r.tstring()
        if kind == "stdstring":  # object-wise std::string member: [count][version] + string (spec §6.5)
            v, counted, ck, end = r.header()
            reps = p.get("reps", 1)  # a fixed array of strings: one wrapper, then the strings
            val = Stl(v, r.tstring() if reps == 1 else [r.tstring() for _ in range(reps)])
            if end is not None and r.pos != end:
                raise ValueError(f"{owner.cls}.{name}: string ends at {r.pos}, byte count says {end}")
            return val
        if kind == "tobject":
            return self._r_tobject(r, "TObject")
        if kind == "wrapped_array":
            v, counted, ck, end = r.header()
            rd = {85: r.tstring, 86: lambda: self._r_tobject(r, "TObject"),
                  87: lambda: self.read_object(r, "TNamed")}[p["kind"]]
            return Stl(v, [rd() for _ in range(p["n"])])
        if kind == "inline":
            if p["n"]:
                return [self.read_object(r, p["cls"]) for _ in range(p["n"])]
            return self.read_object(r, p["cls"])
        if kind == "tagged":
            if p["n"]:
                return [self.read_tagged(r) for _ in range(p["n"])]
            return self.read_tagged(r)
        if kind == "novt":
            return self.read_object(r, p["cls"]) if r.unpack("B") else None
        if kind == "stl":
            # One [count][version] header for the member, also for fixed arrays of collections (spec §6.5).
            start = r.pos
            v, counted, ck, end = r.header()
            try:
                pair_meta = {}
                if v & K_MEMBERWISE:
                    vver = r.unpack("h")
                    vck = r.unpack("I") if vver <= 0 else None
                    vcls, flat = self.value_program(p["type"])
                    mw = {"vclass": vcls, "vversion": vver, "vchecksum": vck, "pair_versions": {}}
                    reps = [self.read_mw_body(r, vcls, vver, flat, mw["pair_versions"]) for _ in range(p["reps"])]
                else:
                    reps, mw = [self.read_body(r, p["type"], pair_meta) for _ in range(p["reps"])], None
                if r.pos != end:
                    raise ValueError(f"collection ends at {r.pos}, byte count says {end}")
                # the member-wise bit is a property of the encoding (mw), not of the version
                return Stl(v & ~K_MEMBERWISE, reps[0] if p["reps"] == 1 else reps, mw, pair_meta or None)
            except (ValueError, LookupError, NotImplementedError, KeyError, struct.error) as err:
                r.pos = start
                r.notes.append(f"{owner.cls}.{name}: collection kept opaque ({type(err).__name__}: {err})")
                return Opaque(p["type"], r.raw(end - start), f"collection: {err}")
        if kind == "charstar":
            return r.raw(r.unpack("i")).decode("latin-1")
        if kind == "bits":
            bits = r.unpack("I")
            return (bits, r.unpack("H")) if bits & K_IS_REFERENCED else bits
        if kind == "loop":
            v, counted, ck, end = r.header()
            n = lookup(owner, p["counter"])
            items = []
            for _ in range(p["reps"]):
                for _ in range(n if n else 0):
                    items.append(self.read_tagged(r) if p["ptr"] else self.read_object(r, p["cls"]))
            if end is not None and r.pos != end:
                raise ValueError(f"loop member {name}: byte count says {end}, decoder at {r.pos}")
            return Loop(v, items)
        if kind == "custom":
            start = r.pos
            v, counted, ck, end = r.header()
            if end is None:
                raise ValueError(f"custom-streamed member {name} without byte count")
            r.pos = start
            r.notes.append(f"{owner.cls}.{name}: custom-streamed member kept opaque")
            return Opaque(p["type"], r.raw(end - start), "custom-streamed member")
        raise NotImplementedError(kind)

    def write_op(self, w, op, owner):
        kind, name, p = op
        val = owner.fields[name]
        if kind == "base":
            self.write_object(w, val)
        elif kind == "prim":
            w.pack(p["fmt"], val)
        elif kind == "fixed":
            for x in val:
                w.pack(p["fmt"], x)
        elif kind == "reduced":
            for x in (val if p["n"] else [val]):
                self.write_reduced(w, x)
        elif kind == "counted":
            if not val:
                w.pack("B", 0)
                return
            n = lookup(owner, p["counter"])
            if len(val) != p["reps"] * n:
                raise ValueError(f"{owner.cls}.{name}: {len(val)} values but counter {p['counter']} = {n}")
            w.pack("B", 1)
            for x in val:
                self.write_reduced(w, x) if p["elem"] in (9, 19) else w.pack(BASIC_FMT[p["elem"]], x)
        elif kind == "tstring":
            w.tstring(val)
        elif kind == "stdstring":
            mark = w.begin(val.version)
            for x in (val.items if isinstance(val.items, list) else [val.items]):
                w.tstring(x)
            w.end(mark)
        elif kind == "tobject":
            self._w_tobject(w, val)
        elif kind == "wrapped_array":
            mark = w.begin(val.version)
            for x in val.items:
                {85: w.tstring, 86: lambda o: self._w_tobject(w, o),
                 87: lambda o: self.write_object(w, o)}[p["kind"]](x)
            w.end(mark)
        elif kind == "inline":
            for x in (val if p["n"] else [val]):
                self.write_object(w, x)
        elif kind == "tagged":
            for x in (val if p["n"] else [val]):
                self.write_tagged(w, x)
        elif kind == "novt":
            if val is None:
                w.pack("B", 0)
            else:
                w.pack("B", 1)
                self.write_object(w, val)
        elif kind == "stl":
            if isinstance(val, Opaque):
                w.buf += val.raw
                return
            mark = w.begin((val.version | K_MEMBERWISE) if val.mw else (val.version & ~K_MEMBERWISE))
            reps = val.items if p["reps"] > 1 else [val.items]
            if val.mw:
                w.pack("h", val.mw["vversion"])
                if val.mw["vchecksum"] is not None:
                    w.pack("I", val.mw["vchecksum"])
                vcls, flat = self.value_program(p["type"])
                for items in reps:
                    self.write_mw_body(w, vcls, flat, items, val.mw.get("pair_versions", {}))
            else:
                for items in reps:
                    self.write_body(w, p["type"], items, val.pair_meta)
            w.end(mark)
        elif kind == "charstar":
            raw = val.encode("latin-1")
            w.pack("i", len(raw))
            w.buf += raw
        elif kind == "bits":
            if isinstance(val, tuple):
                w.pack("I", val[0])
                w.pack("H", val[1])
            else:
                w.pack("I", val)
        elif kind == "loop":
            mark = w.begin(val.version, True, None)
            for it in val.items:
                if p["ptr"]:
                    self.write_tagged(w, it)
                else:
                    self.write_object(w, it)
            w.end(mark)
        elif kind == "custom":
            w.buf += val.raw
        else:
            raise NotImplementedError(kind)

    # ---------------------------------------------------------------- member-wise collections (§6.5, §14.11)
    @staticmethod
    def norm(name):
        return name.replace("std::", "").replace("const ", "").replace(" ", "")

    def find_schema(self, cls):
        n = self.norm(cls)
        for k in self.schemas:
            if self.norm(k) == n:
                return k
        return None

    def type_op(self, name, tn):
        """Op for a member given only its C++ type (used for synthesised pair<K,V> layouts)."""
        tn = tn.strip()
        if tn in NAME_FMT:
            return ("prim", name, {"fmt": NAME_FMT[tn]})
        if tn in ("string", "std::string"):
            return ("stdstring", name, {})
        if tn == "TString":
            return ("tstring", name, {})
        if tn.endswith("*"):
            return ("tagged", name, {"n": 0})
        head, _ = split_template_args(tn)
        if head in COLLECTIONS:
            return ("stl", name, {"type": tn, "reps": 1})
        return ("inline", name, {"cls": tn, "n": 0})

    def flatten(self, cls, path=()):
        """The member list streamed member-wise: base classes are expanded in place (no base header)."""
        out = []
        for op in self.ops_for(cls):
            if op[0] == "base" and op[1] != "TObject" and self.find_schema(op[1]):
                out += self.flatten(self.find_schema(op[1]), path + (op[1],))
            else:
                out.append((op, path))
        return out

    def value_program(self, collection_type):
        """(value class name, flattened member ops) for the element class of a collection type."""
        head, args = split_template_args(collection_type)
        if head in ("map", "multimap", "unordered_map", "unordered_multimap"):
            vcls = f"pair<{args[0]},{args[1]}>"
        else:
            vcls = args[0]
        known = self.find_schema(vcls)
        if known:
            return known, self.flatten(known)
        h2, pargs = split_template_args(vcls)
        if h2 == "pair":  # ROOT writes no TStreamerInfo for e.g. pair<int,Hit>: synthesise first/second
            return vcls, [(self.type_op("first", pargs[0]), ()), (self.type_op("second", pargs[1]), ())]
        raise LookupError(f"no TStreamerInfo for collection value class {vcls}")

    def _at_path(self, obj, path):
        for base in path:
            if base not in obj.fields:
                info = self.schemas.get(base)
                obj.fields[base] = Obj(base, info["fClassVersion"] if info else 1)
            obj = obj.fields[base]
        return obj

    def read_mw_members(self, r, objs, flat):
        """Each member in turn for all objects. Collection/string members share ONE [count][version] header."""
        for op, path in flat:
            kind, name, p = op
            targets = [self._at_path(o, path) for o in objs]
            if kind in ("stl", "stdstring"):
                v, counted, ck, end = r.header()
                if v & K_MEMBERWISE:
                    # nested member-wise: ONE header with the bit, the value-class version (+checksum), then for
                    # each outer element a complete member-wise body (Int32 n + members).
                    vver = r.unpack("h")
                    vck = r.unpack("I") if vver <= 0 else None
                    vcls, vflat = self.value_program(p["type"])
                    mw = {"vclass": vcls, "vversion": vver, "vchecksum": vck, "pair_versions": {}}
                    for t in targets:
                        t.fields[name] = Stl(v & ~K_MEMBERWISE, self.read_mw_body(r, vcls, vver, vflat, mw["pair_versions"]),
                                             dict(mw))
                elif kind == "stdstring":
                    for t in targets:  # same value shape as object-wise members: Stl(version, items)
                        t.fields[name] = Stl(v, r.tstring())
                else:
                    meta = {}
                    for t in targets:
                        t.fields[name] = Stl(v, self.read_body(r, p["type"], meta), None, meta or None)
                if end is not None and r.pos != end:
                    raise ValueError(f"member-wise {name}: ends at {r.pos}, byte count says {end}")
            else:
                for t in targets:
                    t.fields[name] = self.read_op(r, op, t)

    def write_mw_members(self, w, objs, flat):
        for op, path in flat:
            kind, name, p = op
            targets = [self._at_path(o, path) for o in objs]
            if kind in ("stl", "stdstring"):
                vals = [t.fields[name] for t in targets]
                if any(isinstance(x, Opaque) for x in vals):
                    raise NotImplementedError("opaque collection inside a member-wise one")
                nested = [x.mw for x in vals if x.mw]
                if nested and len(nested) != len(vals):
                    raise ValueError(f"{name}: member-wise and object-wise values mixed in one member-wise group")
                version = vals[0].version  # one shared header; ROOT writes the same version for all
                mark = w.begin((version | K_MEMBERWISE) if nested else version)
                if nested:
                    mw = nested[0]
                    w.pack("h", mw["vversion"])
                    if mw["vchecksum"] is not None:
                        w.pack("I", mw["vchecksum"])
                    vcls, vflat = self.value_program(p["type"])
                    for x in vals:
                        self.write_mw_body(w, vcls, vflat, x.items, mw.get("pair_versions", {}))
                else:
                    for x in vals:
                        w.tstring(x.items) if kind == "stdstring" else self.write_body(w, p["type"], x.items, x.pair_meta)
                w.end(mark)
            else:
                for t in targets:
                    self.write_op(w, op, t)

    def read_mw_body(self, r, vcls, vver, flat, pair_versions):
        n = r.unpack("i")
        info = self.schemas.get(vcls)
        objs = [Obj(vcls, vver if vver > 0 else (info["fClassVersion"] if info else 1)) for _ in range(n)]
        if n:
            self.read_mw_members(r, objs, flat)
        if split_template_args(vcls)[0] == "pair":
            # Pairs surface as plain (first, second) tuples, as in object-wise collections; the shared header
            # version of a string/collection member is kept on the collection (mw["pair_versions"]).
            def plain(o, k):
                x = o.fields[k]
                if isinstance(x, Stl) and x.mw is None:  # a member-wise nested collection keeps its node
                    pair_versions[k] = x.version
                    return x.items
                return x
            return [(plain(o, "first"), plain(o, "second")) for o in objs]
        return objs

    def write_mw_body(self, w, vcls, flat, items, pair_versions):
        w.pack("i", len(items))
        if not items:
            return
        kinds = {op[1]: op[0] for op, _ in flat}

        def wrap(k, x):
            if isinstance(x, Stl):
                return x
            return Stl(pair_versions.get(k, STL_WRAPPER_VERSION), x) if kinds.get(k) in ("stl", "stdstring") else x
        objs = [Obj(vcls, 1, {"first": wrap("first", it[0]), "second": wrap("second", it[1])})
                if isinstance(it, tuple) else it for it in items]
        self.write_mw_members(w, objs, flat)

    # ---------------------------------------------------------------- reduced precision (§6.3), kept raw
    @staticmethod
    def _reduced_mode(kind, title):
        rng = _parse_range(title)
        if rng is None:
            return ("f",) if kind == 9 else ("t", 12)
        lo, hi, nbits = rng
        if lo == 0 and hi == 0:
            return ("t", nbits)
        return ("u",)

    def read_reduced(self, r, kind, title):
        mode = self._reduced_mode(kind, title)
        if mode[0] == "f":
            return ("f", r.unpack("f"))
        if mode[0] == "u":
            return ("u", r.unpack("I"))
        return ("t", r.unpack("B"), r.unpack("H"))

    def write_reduced(self, w, x):
        if x[0] == "f":
            w.pack("f", x[1])
        elif x[0] == "u":
            w.pack("I", x[1])
        else:
            w.pack("B", x[1])
            w.pack("H", x[2])

    # ---------------------------------------------------------------- collection bodies (§6.5, object-wise)
    def read_body(self, r, tn, pair_meta=None):
        head, args = split_template_args(tn)
        n = r.unpack("i")
        if head == "bitset":  # Int32 N, then N bytes, one per bit, bit 0 first (spec §6.5)
            return [r.unpack("B") for _ in range(n)]
        if head in ("map", "multimap", "unordered_map", "unordered_multimap"):
            # object-wise maps: key then value, no pair object header (observed, ROOT 6.42)
            return [(self.read_value(r, args[0]), self.read_value(r, args[1])) for _ in range(n)]
        if split_template_args(args[0])[0] == "pair":
            meta = pair_meta if pair_meta is not None else {}
            return [self.read_pair_object(r, args[0], meta) for _ in range(n)]
        return [self.read_value(r, args[0]) for _ in range(n)]

    def write_body(self, w, tn, items, pair_meta=None):
        head, args = split_template_args(tn)
        w.pack("i", len(items))
        if head == "bitset":
            for b in items:
                w.pack("B", b)
            return
        is_pair = head not in ("map", "multimap", "unordered_map", "unordered_multimap") and \
            split_template_args(args[0])[0] == "pair"
        for it in items:
            if head in ("map", "multimap", "unordered_map", "unordered_multimap"):
                self.write_value(w, args[0], it[0])
                self.write_value(w, args[1], it[1])
            elif is_pair:
                self.write_pair_object(w, args[0], it, pair_meta or {})
            else:
                self.write_value(w, args[0], it)

    def pair_ops(self, tn):
        known = self.find_schema(tn)
        if known:
            return self.ops_for(known)
        _, pargs = split_template_args(tn)
        return [self.type_op("first", pargs[0]), self.type_op("second", pargs[1])]

    def read_pair_object(self, r, tn, meta):
        """An element of an object-wise collection of pairs: a full object ([count][version (0 + checksum for
        the 'foreign' pair class)][first][second]) returned as a plain (first, second) tuple."""
        v, counted, ck, end = r.header()
        meta.setdefault("version", v)
        meta.setdefault("checksum", ck)
        tmp = Obj(tn)
        for op in self.pair_ops(tn):
            x = self.read_op(r, op, tmp)
            if isinstance(x, Stl):
                meta.setdefault("member_versions", {})[op[1]] = x.version
                x = x.items
            tmp.fields[op[1]] = x
        if end is not None and r.pos != end:
            raise ValueError(f"pair element ends at {r.pos}, byte count says {end}")
        return (tmp.fields["first"], tmp.fields["second"])

    def write_pair_object(self, w, tn, it, meta):
        version, checksum = meta.get("version", 0), meta.get("checksum")
        if version <= 0 and checksum is None:
            # pair<> has no ClassDef: ROOT writes version 0 + the class checksum, taken from its TStreamerInfo
            known = self.find_schema(tn)
            if not known:
                raise LookupError(f"cannot write {tn} object-wise: no TStreamerInfo to take its checksum from")
            checksum = self.schemas[known]["fCheckSum"]
        mark = w.begin(version, True, checksum)
        tmp = Obj(tn, fields={"first": it[0], "second": it[1]})
        for op in self.pair_ops(tn):
            if op[0] in ("stl", "stdstring"):
                tmp.fields[op[1]] = Stl(meta.get("member_versions", {}).get(op[1], STL_WRAPPER_VERSION),
                                        tmp.fields[op[1]])
            self.write_op(w, op, tmp)
        w.end(mark)

    def read_value(self, r, tn):
        tn = tn.strip()
        if tn in NAME_FMT:
            return r.unpack(NAME_FMT[tn])
        if tn in self.scalar_types and tn not in self.schemas:
            return r.unpack(self.scalar_types[tn])
        if tn in ("string", "std::string", "TString"):
            return r.tstring()
        if tn.endswith("*"):
            return self.read_tagged(r)
        head, args = split_template_args(tn)
        if head in COLLECTIONS or head == "bitset":
            return self.read_body(r, tn)
        if head == "pair":
            return (self.read_value(r, args[0]), self.read_value(r, args[1]))
        return self.read_object(r, tn)

    def write_value(self, w, tn, v):
        tn = tn.strip()
        if tn in self.scalar_types and tn not in self.schemas and tn not in NAME_FMT:
            w.pack(self.scalar_types[tn], v)
            return
        if tn in NAME_FMT:
            w.pack(NAME_FMT[tn], v)
        elif tn in ("string", "std::string", "TString"):
            w.tstring(v)
        elif tn.endswith("*"):
            self.write_tagged(w, v)
        else:
            head, args = split_template_args(tn)
            if head in COLLECTIONS or head == "bitset":
                if isinstance(v, Stl):  # a node kept from a member-wise pair member, written object-wise here
                    v = v.items
                self.write_body(w, tn, v)
            elif head == "pair":
                self.write_value(w, args[0], v[0])
                self.write_value(w, args[1], v[1])
            else:
                self.write_object(w, v)

    # ---------------------------------------------------------------- hand-written codecs (spec A.2, §4.4)
    def _r_tobject(self, r, _):
        v, counted, ck, end = r.header()
        f = {"fUniqueID": r.unpack("I"), "fBits": r.unpack("I")}
        if f["fBits"] & K_IS_REFERENCED:
            f["pidf"] = r.unpack("H")
        return Obj("TObject", v, f, counted)

    def _w_tobject(self, w, o):
        mark = w.begin(o.version, o.counted)
        w.pack("I", o["fUniqueID"])
        w.pack("I", o["fBits"])
        if "pidf" in o.fields:
            w.pack("H", o["pidf"])
        w.end(mark)

    def _r_tnamed(self, r, _):
        v, c, ck, end = r.header()
        return Obj("TNamed", v, {"TObject": self._r_tobject(r, 0), "fName": r.tstring(), "fTitle": r.tstring()}, c)

    def _w_tnamed(self, w, o):
        mark = w.begin(o.version, o.counted)
        self._w_tobject(w, o["TObject"])
        w.tstring(o["fName"])
        w.tstring(o["fTitle"])
        w.end(mark)

    def _r_tobjstring(self, r, _):
        v, c, ck, end = r.header()
        return Obj("TObjString", v, {"TObject": self._r_tobject(r, 0), "fString": r.tstring()}, c)

    def _w_tobjstring(self, w, o):
        mark = w.begin(o.version, o.counted)
        self._w_tobject(w, o["TObject"])
        w.tstring(o["fString"])
        w.end(mark)

    def _r_tlist(self, r, cls):
        v, c, ck, end = r.header()
        if v <= 3:
            raise NotImplementedError("TList version <= 3")
        f = {"TObject": self._r_tobject(r, 0), "fName": r.tstring(), "items": []}
        for _ in range(r.unpack("i")):
            obj = self.read_tagged(r)
            n = r.unpack("B")
            if n == 255:
                n = r.unpack("i")
            f["items"].append((obj, r.raw(n).decode("latin-1")))
        return Obj(cls, v, f, c)

    def _w_tlist(self, w, o):
        mark = w.begin(o.version, o.counted)
        self._w_tobject(w, o["TObject"])
        w.tstring(o["fName"])
        w.pack("i", len(o["items"]))
        for obj, opt in o["items"]:
            self.write_tagged(w, obj)
            w.tstring(opt)  # same 1-byte / 255+Int32 length encoding as a TString
        w.end(mark)

    def _r_tobjarray(self, r, cls):
        v, c, ck, end = r.header()
        f = {"TObject": self._r_tobject(r, 0), "fName": r.tstring()}
        n = r.unpack("i")
        f["fLowerBound"] = r.unpack("i")
        f["items"] = [self.read_tagged(r) for _ in range(n)]
        return Obj(cls, v, f, c)

    def _w_tobjarray(self, w, o):
        mark = w.begin(o.version, o.counted)
        self._w_tobject(w, o["TObject"])
        w.tstring(o["fName"])
        w.pack("i", len(o["items"]))
        w.pack("i", o["fLowerBound"])
        for x in o["items"]:
            self.write_tagged(w, x)
        w.end(mark)

    def _r_tmap(self, r, cls):
        v, c, ck, end = r.header()
        f = {"TObject": self._r_tobject(r, 0), "fName": r.tstring()}
        f["pairs"] = [(self.read_tagged(r), self.read_tagged(r)) for _ in range(r.unpack("i"))]
        return Obj(cls, v, f, c)

    def _w_tmap(self, w, o):
        mark = w.begin(o.version, o.counted)
        self._w_tobject(w, o["TObject"])
        w.tstring(o["fName"])
        w.pack("i", len(o["pairs"]))
        for k, val in o["pairs"]:
            self.write_tagged(w, k)
            self.write_tagged(w, val)
        w.end(mark)

    def _r_refarray(self, r, cls):
        v, c, ck, end = r.header()
        f = {"TObject": self._r_tobject(r, 0), "fName": r.tstring()}
        n = r.unpack("i")
        f["fLowerBound"], f["pidf"] = r.unpack("i"), r.unpack("H")
        f["uids"] = [r.unpack("I") for _ in range(n)]
        return Obj(cls, v, f, c)

    def _w_refarray(self, w, o):
        mark = w.begin(o.version, o.counted)
        self._w_tobject(w, o["TObject"])
        w.tstring(o["fName"])
        w.pack("i", len(o["uids"]))
        w.pack("i", o["fLowerBound"])
        w.pack("H", o["pidf"])
        for u in o["uids"]:
            w.pack("I", u)
        w.end(mark)

    def _r_clones(self, r, cls):
        v, c, ck, end = r.header()
        f = {"TObject": self._r_tobject(r, 0), "fName": r.tstring(), "fClassVersion": r.tstring()}
        n = r.unpack("i")
        f["fLowerBound"] = r.unpack("i")
        elem = f["fClassVersion"].split(";")[0]
        if f["TObject"]["fBits"] & K_BYPASS_STREAMER:  # member-wise, same rules as §6.5 member-wise bodies
            info = self.schemas.get(elem)
            objs = [Obj(elem, info["fClassVersion"] if info else 0, counted=False) for _ in range(n)]
            if n:
                self.read_mw_members(r, objs, self.flatten(elem))
            f["items"] = objs
        else:
            f["items"] = [self.read_object(r, elem) if r.unpack("B") else None for _ in range(n)]
        return Obj(cls, v, f, c)

    def _w_clones(self, w, o):
        mark = w.begin(o.version, o.counted)
        self._w_tobject(w, o["TObject"])
        w.tstring(o["fName"])
        w.tstring(o["fClassVersion"])
        w.pack("i", len(o["items"]))
        w.pack("i", o["fLowerBound"])
        elem = o["fClassVersion"].split(";")[0]
        if o["TObject"]["fBits"] & K_BYPASS_STREAMER:
            if o["items"]:
                self.write_mw_members(w, o["items"], self.flatten(elem))
        else:
            for x in o["items"]:
                if x is None:
                    w.pack("B", 0)
                else:
                    w.pack("B", 1)
                    self.write_object(w, x)
        w.end(mark)

    def _r_basket(self, r, cls):
        """A TBasket embedded in TBranch::fBaskets (TBasket::Streamer, spec §7.2): the TKey fields, the basket
        header, the entry offsets (and displacements) when present, then fLast bytes of buffer."""
        f = {"fNbytes": r.unpack("i"), "fKeyVersion": r.unpack("h"), "fObjlen": r.unpack("i"),
             "fDatime": r.unpack("I"), "fKeylen": r.unpack("h"), "fCycle": r.unpack("h")}
        big = f["fKeyVersion"] > 1000
        f["fSeekKey"], f["fSeekPdir"] = (r.unpack("q"), r.unpack("q")) if big else (r.unpack("i"), r.unpack("i"))
        f["fClassName"], f["fName"], f["fTitle"] = r.tstring(), r.tstring(), r.tstring()
        f["version"], f["fBufferSize"], f["fNevBufSize"] = r.unpack("h"), r.unpack("i"), r.unpack("i")
        if f["fNevBufSize"] < 0:
            f["fIOBits"] = r.unpack("B")
        f["fNevBuf"], f["fLast"], f["flag"] = r.unpack("i"), r.unpack("i"), r.unpack("b")
        flag = f["flag"]
        if flag and flag % 10 != 2 and flag < 80 and f["fNevBuf"]:  # no array when the basket is empty
            f["fEntryOffset"] = [r.unpack("i") for _ in range(r.unpack("i"))]
            if flag > 40:
                f["fDisplacement"] = [r.unpack("i") for _ in range(r.unpack("i"))]
        if flag == 1 or flag > 10:
            f["buffer"] = r.raw(f["fLast"])  # starts with fKeylen bytes of key-header space, then the entry data
        return Obj("TBasket", f["version"], f, counted=False)

    def _w_basket(self, w, o):
        f = o.fields
        w.pack("i", f["fNbytes"]); w.pack("h", f["fKeyVersion"]); w.pack("i", f["fObjlen"])
        w.pack("I", f["fDatime"]); w.pack("h", f["fKeylen"]); w.pack("h", f["fCycle"])
        if f["fKeyVersion"] > 1000:
            w.pack("q", f["fSeekKey"]); w.pack("q", f["fSeekPdir"])
        else:
            w.pack("i", f["fSeekKey"]); w.pack("i", f["fSeekPdir"])
        w.tstring(f["fClassName"]); w.tstring(f["fName"]); w.tstring(f["fTitle"])
        w.pack("h", f["version"]); w.pack("i", f["fBufferSize"]); w.pack("i", f["fNevBufSize"])
        if "fIOBits" in f:
            w.pack("B", f["fIOBits"])
        w.pack("i", f["fNevBuf"]); w.pack("i", f["fLast"]); w.pack("b", f["flag"])
        for k in ("fEntryOffset", "fDisplacement"):
            if k in f:
                w.pack("i", len(f[k]))
                for x in f[k]:
                    w.pack("i", x)
        if "buffer" in f:
            w.buf += f["buffer"]

    def _r_tref(self, r, cls):
        """TRef: a bare TObject (fUniqueID = the referenced object's ID), then the process ID index, or the
        UUID string when the kHasUUID bit (0x20) is set (TRef::Streamer)."""
        tobj = self._r_tobject(r, cls)
        f = {"TObject": tobj}
        if tobj["fBits"] & 0x20:
            f["uuid"] = r.tstring()
        else:
            f["pidf"] = r.unpack("H")
        return Obj("TRef", tobj.version, f, counted=False)

    def _w_tref(self, w, o):
        self._w_tobject(w, o["TObject"])
        if "uuid" in o.fields:
            w.tstring(o["uuid"])
        else:
            w.pack("H", o["pidf"])

    def _r_anchor(self, r, cls):
        """RNTuple anchor: schema-driven object + an 8-byte XXH3-64 checksum after the byte count (spec §8.1)."""
        obj = self._schema_object(r, cls)
        obj["_xxh3"] = r.unpack("Q")
        return obj

    def _w_anchor(self, w, o):
        mark = w.begin(o.version, o.counted, o.checksum)
        for op in self.ops_for(o.cls):
            self.write_op(w, op, o)
        w.end(mark)
        w.pack("Q", o["_xxh3"])  # a writer creating a new anchor must compute XXH3-64 of the fields

    def _schema_object(self, r, cls):
        v, counted, checksum, end = r.header()
        obj = Obj(cls, v, {}, counted, checksum)
        for op in self.ops_for(cls):
            obj.fields[op[1]] = self.read_op(r, op, obj)
        if end is not None and r.pos != end:
            raise ValueError(f"byte count says {end}, decoder at {r.pos}")
        return obj

    def _r_streamerinfo(self, r, cls):
        v, c, ck, end = r.header()
        f = {"TNamed": self.read_object(r, "TNamed")}
        f["fName"] = f["TNamed"]["fName"]
        f["fCheckSum"], f["fClassVersion"] = r.unpack("I"), r.unpack("i")
        f["elements"] = self.read_tagged(r)
        return Obj(cls, v, f, c)

    def _w_streamerinfo(self, w, o):
        mark = w.begin(o.version, o.counted)
        self.write_object(w, o["TNamed"])
        w.pack("I", o["fCheckSum"])
        w.pack("i", o["fClassVersion"])
        self.write_tagged(w, o["elements"])
        w.end(mark)

    def _r_element(self, cls):
        def rd(r, _):
            v, c, ck, end = r.header()
            if cls == "TStreamerSTLstring":
                return Obj(cls, v, {"_base": self._r_element("TStreamerSTL")(r, 0)._fields_flat()}, c)
            bv, bc, bck, bend = r.header()
            named = self.read_object(r, "TNamed")
            base = {"_v": bv, "_c": bc, "TNamed": named, "fName": named["fName"], "fTitle": named["fTitle"]}
            for k in ("fType", "fSize", "fArrayLength", "fArrayDim"):
                base[k] = r.unpack("i")
            base["fMaxIndex"] = [r.unpack("i") for _ in range(5)]
            base["fTypeName"] = r.tstring()
            f = {"_base": Obj("TStreamerElement", bv, base, bc)}
            for name, fmt in ELEMENT_EXTRAS[cls]:
                f[name] = r.tstring() if fmt == "s" else r.unpack(fmt)
            return Obj(cls, v, f, c)
        return rd

    def _w_element(self, cls):
        def wr(w, o):
            mark = w.begin(o.version, o.counted)
            if cls == "TStreamerSTLstring":
                self._w_element("TStreamerSTL")(w, o["_base"]["_stl"])
                w.end(mark)
                return
            base = o["_base"]
            bmark = w.begin(base.version, base.counted)
            self.write_object(w, base["TNamed"])
            for k in ("fType", "fSize", "fArrayLength", "fArrayDim"):
                w.pack("i", base[k])
            for x in base["fMaxIndex"]:
                w.pack("i", x)
            w.tstring(base["fTypeName"])
            w.end(bmark)
            for name, fmt in ELEMENT_EXTRAS[cls]:
                w.tstring(o[name]) if fmt == "s" else w.pack(fmt, o[name])
            w.end(mark)
        return wr


ELEMENT_EXTRAS = {
    "TStreamerBase": [("fBaseVersion", "i")],
    "TStreamerBasicType": [],
    "TStreamerBasicPointer": [("fCountVersion", "i"), ("fCountName", "s"), ("fCountClass", "s")],
    "TStreamerLoop": [("fCountVersion", "i"), ("fCountName", "s"), ("fCountClass", "s")],
    "TStreamerObject": [],
    "TStreamerObjectAny": [],
    "TStreamerObjectPointer": [],
    "TStreamerObjectAnyPointer": [],
    "TStreamerString": [],
    "TStreamerSTL": [("fSTLtype", "i"), ("fCtype", "i")],
    "TStreamerSTLstring": [],
}


def _fields_flat(self):
    """TStreamerSTLstring nests a full TStreamerSTL record; expose its base like other elements."""
    base = self.fields["_base"]
    base.fields["_stl"] = self
    return base


Obj._fields_flat = _fields_flat


# ============================================================================================ key-level API

def read_key_object(codec: Codec, key_buffer: bytes, keylen: int, cls: str):
    """Decode the object stored in one key. key_buffer = key header bytes + uncompressed payload."""
    r = Reader(key_buffer, keylen)
    top = Obj(cls)
    r.objects[TOP_LEVEL_OFFSET] = top
    obj = codec.read_object(r, cls, end_hint=len(key_buffer), holder=top)
    if r.pos != len(key_buffer):
        raise ValueError(f"{cls}: {len(key_buffer) - r.pos} trailing bytes")
    return obj, r.notes


def write_key_object(codec: Codec, obj, keylen: int) -> bytes:
    """Encode one top-level object as a key payload (positions measured from the key start = keylen)."""
    w = Writer(keylen)
    w.objects[id(obj)] = TOP_LEVEL_OFFSET
    codec.write_object(w, obj)
    return bytes(w.buf)


def streamer_info_record(codec: Codec, classes, keylen: int) -> bytes:
    """The StreamerInfo key payload a writer must emit (spec A.4): a TList of the TStreamerInfo of every class in
    `classes`, plus their bases and member classes (closure), in the codec's schema order."""
    need, todo = set(), [c for c in classes if c in codec.schemas]
    while todo:
        cls = todo.pop()
        if cls in need:
            continue
        need.add(cls)
        for kind, name, p in codec.ops_for(cls):
            dep = name if kind == "base" else p.get("cls") if kind in ("inline", "novt") else None
            if dep and dep in codec.schemas and dep not in need:
                todo.append(dep)
    infos = [i for name, i in codec.schemas.items() if name in need]
    tlist = Obj("TList", 5, {"TObject": Obj("TObject", 1, {"fUniqueID": 0, "fBits": 0}, counted=False),
                             "fName": "", "items": [(i, "") for i in infos]})
    return write_key_object(Codec(), tlist, keylen)


def streamer_infos(codec_list_value: Obj):
    """TStreamerInfo objects from a decoded StreamerInfo TList value."""
    return [o for o, _ in codec_list_value["items"] if isinstance(o, Obj) and o.cls == "TStreamerInfo"]


def to_objectwise(value):
    """Clear the member-wise storage mode everywhere in a value tree (spec §14.11)."""
    seen = set()

    def walk(v):
        if id(v) in seen:
            return
        seen.add(id(v))
        if isinstance(v, Stl):
            v.mw = None
            walk(v.items)
        elif isinstance(v, Obj):
            for x in v.fields.values():
                walk(x)
        elif isinstance(v, (list, tuple)):
            for x in v:
                walk(x)
    walk(value)


def default_object(codec: Codec, cls: str):
    """A new object of `cls` with every member at a neutral default, built from its schema (spec §14.6)."""
    if cls == "TObject":
        return Obj("TObject", 1, {"fUniqueID": 0, "fBits": 0}, counted=False)
    if cls == "TNamed":
        return Obj("TNamed", 1, {"TObject": default_object(codec, "TObject"), "fName": "", "fTitle": ""})
    if cls in ARRAY_FMT:
        return Obj(cls, 0, {"values": []}, counted=False)
    if cls in ("TList", "THashList"):
        return Obj(cls, 5, {"TObject": default_object(codec, "TObject"), "fName": "", "items": []})
    info = codec.schemas[cls]
    obj = Obj(cls, info["fClassVersion"])
    for kind, name, p in codec.ops_for(cls):
        if kind == "base":
            obj[name] = default_object(codec, name)
        elif kind == "prim":
            obj[name] = 0.0 if p["fmt"] in "fd" else 0
        elif kind == "fixed":
            obj[name] = [0.0 if p["fmt"] in "fd" else 0] * p["n"]
        elif kind == "reduced":
            mode = codec._reduced_mode(p["kind"], p["title"])
            zero = ("f", 0.0) if mode[0] == "f" else (("u", 0) if mode[0] == "u" else ("t", 0, 0))
            obj[name] = [zero] * p["n"] if p["n"] else zero
        elif kind == "counted":
            obj[name] = None
        elif kind == "tstring":
            obj[name] = ""
        elif kind == "stdstring":
            obj[name] = Stl(STL_WRAPPER_VERSION, "")
        elif kind == "tobject":
            obj[name] = default_object(codec, "TObject")
        elif kind == "inline":
            obj[name] = [default_object(codec, p["cls"]) for _ in range(p["n"])] if p["n"] else \
                default_object(codec, p["cls"])
        elif kind == "tagged":
            obj[name] = [None] * p["n"] if p["n"] else None
        elif kind == "novt":
            obj[name] = None
        elif kind == "stl":
            obj[name] = Stl(STL_WRAPPER_VERSION, [[] for _ in range(p["reps"])] if p["reps"] > 1 else [])
        else:
            raise NotImplementedError(f"default for {kind} member {cls}.{name}")
    return obj


STL_WRAPPER_VERSION = 10  # = TStreamerInfo class version of the writing ROOT (6.36+); spec §6.5
