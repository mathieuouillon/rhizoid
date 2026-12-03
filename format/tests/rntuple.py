"""RNTuple reader written from spec §8 alone (pure Python, standard library + the codecs of this folder).

Anchor -> header/footer envelopes -> schema -> page lists -> pages -> column decoding -> field values.
Values come out as plain Python objects (numbers, str, lists, dicts keyed by field name), the same shape as
ROOT's RNTupleReader::Show JSON, so the two can be compared.
"""

import math
import struct

import rootobject as ro
import rootspec_reference as ref
import xxhash_py

# --------------------------------------------------------------------------------------------- primitives

COLUMN_TYPES = {  # id: (name, bits)  spec §8.6
    0x00: ("Bit", 1), 0x01: ("Byte", 8), 0x02: ("Char", 8), 0x03: ("Int8", 8), 0x04: ("UInt8", 8),
    0x05: ("Int16", 16), 0x06: ("UInt16", 16), 0x07: ("Int32", 32), 0x08: ("UInt32", 32), 0x09: ("Int64", 64),
    0x0A: ("UInt64", 64), 0x0B: ("Real16", 16), 0x0C: ("Real32", 32), 0x0D: ("Real64", 64),
    0x0E: ("Index32", 32), 0x0F: ("Index64", 64), 0x10: ("Switch", 96), 0x11: ("SplitInt16", 16),
    0x12: ("SplitUInt16", 16), 0x13: ("SplitInt32", 32), 0x14: ("SplitUInt32", 32), 0x15: ("SplitInt64", 64),
    0x16: ("SplitUInt64", 64), 0x17: ("SplitReal16", 16), 0x18: ("SplitReal32", 32), 0x19: ("SplitReal64", 64),
    0x1A: ("SplitIndex32", 32), 0x1B: ("SplitIndex64", 64), 0x1C: ("Real32Trunc", None),
    0x1D: ("Real32Quant", None),
}
INT_FMT = {8: "b", 16: "h", 32: "i", 64: "q"}
UINT_FMT = {8: "B", 16: "H", 32: "I", 64: "Q"}


class R:
    """Little-endian reader over bytes."""

    def __init__(self, b, pos=0):
        self.b, self.pos = b, pos

    def u(self, fmt):
        v = struct.unpack_from("<" + fmt, self.b, self.pos)
        self.pos += struct.calcsize("<" + fmt)
        return v[0] if len(v) == 1 else v

    def string(self):
        n = self.u("I")
        s = self.b[self.pos:self.pos + n].decode("utf-8")
        self.pos += n
        return s

    def flags(self):
        out, bit = 0, 0
        while True:
            w = self.u("q")
            out |= (w & 0x7FFFFFFFFFFFFFFF) << bit
            bit += 63
            if w >= 0:
                return out

    def frame(self):
        """-> (kind, end, n) for a record ('rec') or list ('list') frame starting here."""
        start = self.pos
        size = self.u("q")
        if size >= 0:
            return "rec", start + size, None
        n = self.u("I")
        return "list", start - size, n

    def locator(self):
        start = self.pos
        head = self.u("i")
        if head >= 0:
            return {"size": head, "offset": self.u("Q")}
        size = head & 0xFFFF
        typ = abs(struct.unpack("b", struct.pack("B", (head >> 24) & 0xFF))[0])
        if typ == 0x01:
            loc = {"size": self.u("Q"), "offset": self.u("Q")}
        else:
            loc = {"unknown_type": typ}
        self.pos = start + size
        return loc

    def envelope_link(self):
        return self.u("Q"), self.locator()


# --------------------------------------------------------------------------------------------- envelopes

def read_envelope(data, seek, nbytes, length, expected_type):
    raw = data[seek:seek + nbytes]
    env = raw if nbytes == length else ref.unzip_payload(raw, length)
    pre = struct.unpack_from("<Q", env, 0)[0]
    if pre & 0xFFFF != expected_type:
        raise ValueError(f"envelope type {pre & 0xFFFF}, expected {expected_type}")
    if pre >> 16 != length:
        raise ValueError(f"envelope length {pre >> 16} != {length}")
    if xxhash_py.xxh3_64(env[:length - 8]) != struct.unpack_from("<Q", env, length - 8)[0]:
        raise ValueError("envelope checksum mismatch")
    return env, struct.unpack_from("<Q", env, length - 8)[0]


def read_schema_lists(r, schema):
    """The four list frames of a schema description (header items 5-8, or the schema extension)."""
    # fields
    _, end, n = r.frame()
    for _ in range(n):
        _, fend, _ = r.frame()
        fv, tv, parent, role, flags = r.u("I"), r.u("I"), r.u("I"), r.u("H"), r.u("H")
        f = {"id": len(schema["fields"]), "field_version": fv, "type_version": tv, "parent": parent, "role": role,
             "flags": flags, "name": r.string(), "type": r.string(), "alias": r.string(), "desc": r.string()}
        if flags & 0x01:
            f["array_size"] = r.u("Q")
        if flags & 0x02:
            f["source"] = r.u("I")
        if flags & 0x04:
            f["checksum"] = r.u("I")
        schema["fields"].append(f)
        r.pos = fend
    r.pos = end
    # columns
    _, end, n = r.frame()
    for _ in range(n):
        _, cend, _ = r.frame()
        typ, bits, field, flags, rep = r.u("H"), r.u("H"), r.u("I"), r.u("H"), r.u("H")
        c = {"id": len(schema["columns"]), "type": typ, "bits": bits, "field": field, "flags": flags, "rep": rep,
             "first": 0}
        if flags & 0x01:
            c["first"] = r.u("q")
        if flags & 0x02:
            c["min"], c["max"] = r.u("d"), r.u("d")
        schema["columns"].append(c)
        r.pos = cend
    r.pos = end
    # alias columns
    _, end, n = r.frame()
    for _ in range(n):
        _, aend, _ = r.frame()
        schema["aliases"].append({"physical": r.u("I"), "field": r.u("I")})
        r.pos = aend
    r.pos = end
    # extra type information
    _, end, n = r.frame()
    for _ in range(n):
        _, xend, _ = r.frame()
        schema["extra"].append({"content": r.u("I"), "type_version": r.u("I"), "type": r.string(),
                                "data": r.b[r.pos + 4:r.pos + 4 + struct.unpack_from("<I", r.b, r.pos)[0]]})
        r.pos = xend
    r.pos = end


class RNTuple:
    def __init__(self, data, anchor):
        self.data = data
        a = anchor
        if a["fVersionEpoch"] != 1:
            raise ValueError(f"unsupported epoch {a['fVersionEpoch']}")
        hdr, hck = read_envelope(data, a["fSeekHeader"], a["fNBytesHeader"], a["fLenHeader"], 1)
        ftr, _ = read_envelope(data, a["fSeekFooter"], a["fNBytesFooter"], a["fLenFooter"], 2)
        self.schema = {"fields": [], "columns": [], "aliases": [], "extra": []}
        r = R(hdr, 8)
        self.flags = r.flags()
        self.name, self.desc, self.writer = r.string(), r.string(), r.string()
        read_schema_lists(r, self.schema)
        r = R(ftr, 8)
        self.flags |= r.flags()
        if self.flags:
            raise ValueError(f"unknown feature flags {self.flags:#x}")
        if r.u("Q") != hck:
            raise ValueError("footer: header checksum mismatch")
        kind, end, _ = r.frame()  # schema extension
        if end > r.pos:
            read_schema_lists(r, self.schema)
        r.pos = end
        _, end, ngroups = r.frame()
        self.clusters = []
        for _ in range(ngroups):
            _, gend, _ = r.frame()
            min_entry, span, nclusters = r.u("Q"), r.u("Q"), r.u("I")
            length, loc = r.envelope_link()
            self._read_page_list(loc, length, hck)
            r.pos = gend
        r.pos = end
        self.fields = self.schema["fields"]
        self.children = {f["id"]: [] for f in self.fields}
        for f in self.fields:
            if f["parent"] != f["id"]:
                self.children[f["parent"]].append(f["id"])
        self.columns_of = {f["id"]: [] for f in self.fields}
        for c in self.schema["columns"]:
            self.columns_of[c["field"]].append(c)
        for a in self.schema["aliases"]:  # projected fields read their physical column
            phys = dict(self.schema["columns"][a["physical"]])
            phys["alias_of"] = a["physical"]
            self.columns_of[a["field"]].append(phys)
        self.entries = sum(c["n"] for c in self.clusters)
        self._col_cache = {}

    def _read_page_list(self, loc, length, hck):
        raw = self.data[loc["offset"]:loc["offset"] + loc["size"]]
        env = raw if loc["size"] == length else ref.unzip_payload(raw, length)
        pre = struct.unpack_from("<Q", env, 0)[0]
        if pre & 0xFFFF != 3 or xxhash_py.xxh3_64(env[:length - 8]) != struct.unpack_from("<Q", env, length - 8)[0]:
            raise ValueError("bad page list envelope")
        r = R(env, 8)
        if r.u("Q") != hck:
            raise ValueError("page list: header checksum mismatch")
        _, end, n = r.frame()
        summaries = []
        for _ in range(n):
            _, send, _ = r.frame()
            first, nf = r.u("Q"), r.u("Q")
            if (nf >> 56) & 0x01:
                raise ValueError("sharded cluster flag set")
            summaries.append({"first": first, "n": nf & ((1 << 56) - 1)})
            r.pos = send
        r.pos = end
        _, end, nclu = r.frame()
        for k in range(nclu):
            _, cend, ncol = r.frame()
            cols = []
            for _ in range(ncol):
                _, pend, npages = r.frame()
                pages = []
                for _ in range(npages):
                    nelem = r.u("i")
                    pages.append({"n": abs(nelem), "checksum": nelem < 0, "loc": r.locator()})
                offset = r.u("q")
                comp = r.u("I") if offset >= 0 else None
                cols.append({"pages": pages, "offset": offset, "compression": comp})
                r.pos = pend
            summaries[k]["columns"] = cols
            r.pos = cend
        r.pos = end
        self.clusters += summaries

    # ----------------------------------------------------------------------------------- columns
    def column_elements(self, col, cluster):
        """All elements of a physical column in one cluster (cluster-local), decoded (spec §8.6)."""
        cid = col.get("alias_of", col["id"])
        key = (cid, cluster)
        if key in self._col_cache:
            return self._col_cache[key]
        col = self.schema["columns"][cid]
        cl = self.clusters[cluster]
        if cid >= len(cl["columns"]):
            vals = None  # column not present in this cluster's page list (added later): treat as deferred
        else:
            info = cl["columns"][cid]
            if info["offset"] < 0:  # suppressed
                vals = None
            else:
                vals = []
                for p in info["pages"]:
                    vals += self._page(col, p)
        self._col_cache[key] = vals
        return vals

    def _page(self, col, p):
        loc, n = p["loc"], p["n"]
        stored = self.data[loc["offset"]:loc["offset"] + loc["size"]]
        if p["checksum"]:
            ck = struct.unpack_from("<Q", self.data, loc["offset"] + loc["size"])[0]
            if xxhash_py.xxh3_64(stored) != ck:
                raise ValueError("page checksum mismatch")
        bits = col["bits"]
        size = (n * bits + 7) // 8
        raw = stored if len(stored) == size else ref.unzip_payload(stored, size)
        return decode_column(col, raw, n)


def _unsplit(raw, n, width):
    out = bytearray(n * width)
    for b in range(width):
        out[b::width] = raw[b * n:(b + 1) * n]
    return bytes(out)


def _bitstream(raw, n, k):
    v = int.from_bytes(raw, "little")
    mask = (1 << k) - 1
    return [(v >> (i * k)) & mask for i in range(n)]


def _half(h):
    return struct.unpack("<e", struct.pack("<H", h))[0]


def decode_column(col, raw, n):
    name, _ = COLUMN_TYPES.get(col["type"], (None, None))
    bits = col["bits"]
    if name is None:
        raise NotImplementedError(f"column type {col['type']:#x}")
    if name == "Bit":
        return [bool(x) for x in _bitstream(raw, n, 1)]
    if name in ("Byte", "UInt8"):
        return list(raw[:n])
    if name == "Char":
        return [chr(x) for x in raw[:n]]
    if name == "Int8":
        return list(struct.unpack(f"<{n}b", raw[:n]))
    if name == "Switch":
        return [struct.unpack_from("<QI", raw, 12 * i) for i in range(n)]
    if name == "Real32Trunc":
        return [struct.unpack("<f", struct.pack("<I", x << (32 - bits)))[0] for x in _bitstream(raw, n, bits)]
    if name == "Real32Quant":
        lo, hi = col["min"], col["max"]
        scale = (hi - lo) / ((1 << bits) - 1)  # ROOT's evaluation, in double precision (spec §8.6); ROOT's arm64
        # build fuses q * scale + lo into one multiply-add, which changes the last bits
        return [min(math.fma(q, scale, lo), hi) for q in _bitstream(raw, n, bits)]
    split = name.startswith("Split")
    base = name[5:] if split else name
    width = bits // 8
    if split:
        raw = _unsplit(raw, n, width)
    if base == "Real16":
        return [_half(h) for h in struct.unpack(f"<{n}H", raw[:2 * n])]
    if base in ("Real32", "Real64"):
        return list(struct.unpack(f"<{n}{'f' if bits == 32 else 'd'}", raw[:n * width]))
    if base.startswith("Index"):
        vals = list(struct.unpack(f"<{n}{UINT_FMT[bits]}", raw[:n * width]))
        if split:  # delta encoding (spec §8.6): running sum per page
            m = (1 << bits) - 1
            for i in range(1, n):
                vals[i] = (vals[i] + vals[i - 1]) & m
        return vals
    signed = base.startswith("Int")
    vals = list(struct.unpack(f"<{n}{UINT_FMT[bits]}", raw[:n * width]))
    if split and signed:  # zigzag
        vals = [(z >> 1) ^ -(z & 1) for z in vals]
    elif signed:
        vals = [v - (1 << bits) if v >= 1 << (bits - 1) else v for v in vals]
    return vals


# ----------------------------------------------------------------------------------- field values

class FieldReader:
    def __init__(self, nt, codec=None):
        self.nt, self.codec = nt, codec

    def primary_columns(self, fid, cluster):
        """The columns of the field's primary representation in this cluster (spec §8.4)."""
        cols = self.nt.columns_of[fid]
        if not cols:
            return []
        reps = {}
        for c in cols:
            reps.setdefault(c["rep"], []).append(c)
        if len(reps) == 1:
            return next(iter(reps.values()))
        cl = self.nt.clusters[cluster]
        for rep, cs in sorted(reps.items()):
            cid = cs[0].get("alias_of", cs[0]["id"])
            if cid < len(cl["columns"]) and cl["columns"][cid]["offset"] >= 0:
                return cs
        return next(iter(reps.values()))

    def element(self, col, cluster, idx):
        vals = self.nt.column_elements(col, cluster)
        first = col.get("first", 0)
        if vals is None or idx < 0:
            return 0
        local = idx
        if first > 0:  # deferred column (only top-level, spec §8.3): elements before `first` read as zero
            cl = self.nt.clusters[cluster]
            cid = col.get("alias_of", col["id"])
            local = cl["first"] + idx - cl["columns"][cid]["offset"]
            if local < 0:
                return 0
        return vals[local] if local < len(vals) else 0

    def value(self, fid, cluster, idx):
        f = self.nt.fields[fid]
        kids = self.nt.children[fid]
        role, t = f["role"], f["type"]
        cols = self.primary_columns(fid, cluster)
        if role == 4:  # ROOT-streamed object: bytes through the classic codec
            beg, end = self._range(cols[0], cluster, idx)
            raw = bytes(self.element(cols[1], cluster, k) for k in range(beg, end))
            return {"_streamed_bytes": len(raw)}
        if t.startswith("ROOT::RNTupleCardinality"):
            beg, end = self._range(cols[0], cluster, idx)
            return end - beg
        if role == 1 or (role == 0 and t in ("std::string", "string")):  # collection (or string)
            beg, end = self._range(cols[0], cluster, idx)
            if role == 0:
                return "".join(self.element(cols[1], cluster, k) for k in range(beg, end))
            if not kids:  # untyped collection without children
                return [None] * (end - beg)
            child = kids[0]
            items = [self.value(child, cluster, k) for k in range(beg, end)]
            if t.startswith(("std::optional", "std::unique_ptr")):  # a collection of 0 or 1 (spec §8.5)
                return items[0] if items else None
            return items
        if role == 3:  # variant
            index, tag = self.element(cols[0], cluster, idx)
            if tag == 0:
                return None
            return self.value(kids[tag - 1], cluster, index)
        if f["flags"] & 0x01:  # repetitive: fixed-size array (child) or bitset (own Bit column)
            N = f["array_size"]
            if cols:
                return [self.element(cols[0], cluster, idx * N + k) for k in range(N)]
            return [self.value(kids[0], cluster, idx * N + k) for k in range(N)]
        if role == 2 or (role == 0 and not cols and kids):  # record, or wrapper (enum, atomic)
            if role == 0:
                return self.value(kids[0], cluster, idx)
            return {self.nt.fields[k]["name"]: self.value(k, cluster, idx) for k in kids}
        if not cols:
            return {}
        v = self.element(cols[0], cluster, idx)
        return v

    def _range(self, col, cluster, idx):
        end = self.element(col, cluster, idx)
        beg = self.element(col, cluster, idx - 1) if idx > 0 else 0
        return beg, end

    def entries(self, top_fields=None):
        """Yield (entry, {top-level field name: value}) for every entry."""
        tops = [f["id"] for f in self.nt.fields if f["parent"] == f["id"]]
        if top_fields:
            tops = [t for t in tops if self.nt.fields[t]["name"] in top_fields]
        e = 0
        for c, cl in enumerate(self.nt.clusters):
            for r in range(cl["n"]):
                yield e, {self.nt.fields[t]["name"]: self.value(t, c, r) for t in tops}
                e += 1
