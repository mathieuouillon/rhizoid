"""Minimal reference reader and writer for the classic ROOT file format, following docs/root-file-format-spec.md.

Pure Python, standard library only. Supports ZLIB (algorithm 1) and uncompressed payloads; the other algorithms
use the same 9-byte block framing but need third-party codecs. This is a conformance aid, not a product: it
implements exactly the rules the spec states, so that verify_spec_conformance.py can check them against ROOT.
"""

import lzma
import struct
import zlib

import lz4_py
import xxhash_py

try:  # Python >= 3.14
    from compression import zstd as _zstd
except ImportError:  # pragma: no cover
    _zstd = None

from rootfile_layout import parse_file_header, parse_key, parse_directory_record, read_tstring

K_BYTECOUNT_MASK = 0x40000000
K_NEW_CLASS_TAG = 0xFFFFFFFF
K_CLASS_MASK = 0x80000000
K_MAP_OFFSET = 2
K_IS_REFERENCED = 1 << 4
K_START_BIG_FILE = 2_000_000_000


# ------------------------------------------------------------------------------------------- decompression

def unzip_payload(payload: bytes, objlen: int) -> bytes:
    """Undo ROOT block compression (9-byte headers). Returns payload unchanged if it is not compressed."""
    if len(payload) == objlen:
        return payload
    out = bytearray()
    p = 0
    while p < len(payload) and len(out) < objlen:
        magic = payload[p:p + 2]
        c = payload[p + 3] | payload[p + 4] << 8 | payload[p + 5] << 16
        u = payload[p + 6] | payload[p + 7] << 8 | payload[p + 8] << 16
        block = payload[p + 9:p + 9 + c]
        data = decompress_block(payload[p:p + 3], block, u)
        if len(data) != u:
            raise ValueError(f"block inflated to {len(data)} bytes, header said {u}")
        out += data
        p += 9 + c
    if len(out) != objlen:
        raise ValueError(f"decompressed {len(out)} bytes, key ObjLen is {objlen}")
    return bytes(out)


def decompress_block(magic3: bytes, block: bytes, u: int) -> bytes:
    """One ROOT compression block body (after the 9-byte header) for each algorithm of spec §3."""
    magic = magic3[:2]
    if magic == b"ZL":  # zlib stream (RFC 1950)
        return zlib.decompress(block)
    if magic == b"CS":  # ROOT's legacy deflate: a raw deflate stream (RFC 1951), no zlib header
        return zlib.decompress(block, -15)
    if magic == b"XZ":  # xz container (LZMA2, CRC32 check)
        return lzma.decompress(block, format=lzma.FORMAT_XZ)
    if magic == b"ZS":  # Zstandard frame
        if _zstd is None:
            raise NotImplementedError("ZSTD needs Python >= 3.14 (compression.zstd)")
        return _zstd.decompress(block)
    if magic == b"L4":  # 8-byte big-endian XXH64 of the LZ4 data, then one LZ4 block
        checksum, data = int.from_bytes(block[:8], "big"), block[8:]
        if xxhash_py.xxh64(data) != checksum:
            raise ValueError("LZ4 block checksum mismatch")
        return lz4_py.decompress(data, u)
    raise NotImplementedError(f"unknown compression magic {magic3!r}")


def read_key_buffer(file_bytes: bytes, offset: int):
    """Return (key header, buffer) where buffer = raw key header bytes + uncompressed object bytes.

    Object/class back-references inside the object are byte positions in exactly this buffer (TKey::ReadObj
    copies the key header in front of the payload and starts reading at KeyLen).
    """
    key = parse_key(file_bytes, offset)
    payload = file_bytes[offset + key.keylen:offset + key.nbytes]
    data = unzip_payload(payload, key.objlen)
    return key, file_bytes[offset:offset + key.keylen] + data


# ------------------------------------------------------------------------------------------- TBufferFile reader

class Buffer:
    def __init__(self, data: bytes, pos: int = 0):
        self.data = data
        self.pos = pos
        self.classes = {}  # map offset -> class name
        self.objects = {}  # map offset -> decoded object

    def unpack(self, fmt):
        vals = struct.unpack_from(">" + fmt, self.data, self.pos)
        self.pos += struct.calcsize(">" + fmt)
        return vals if len(vals) > 1 else vals[0]

    def u8(self): return self.unpack("B")
    def i16(self): return self.unpack("h")
    def u16(self): return self.unpack("H")
    def i32(self): return self.unpack("i")
    def u32(self): return self.unpack("I")
    def i64(self): return self.unpack("q")
    def f32(self): return self.unpack("f")
    def f64(self): return self.unpack("d")

    def tstring(self) -> str:
        s, self.pos = read_tstring(self.data, self.pos)
        return s

    def cstring(self) -> str:
        end = self.data.index(b"\0", self.pos)
        s = self.data[self.pos:end].decode("latin-1")
        self.pos = end + 1
        return s

    def version(self):
        """Read [byte count|kByteCountMask] (optional) + Version_t. Returns (version, end position or None)."""
        start = self.pos
        word = self.u32()
        if word & K_BYTECOUNT_MASK:
            count = word & ~K_BYTECOUNT_MASK
            end = start + 4 + count
        else:
            self.pos = start
            end = None
        v = self.i16()
        return v, end

    def check_end(self, end, what):
        if end is not None and self.pos != end:
            raise ValueError(f"{what}: byte count says end at {end}, decoder is at {self.pos}")


def read_tobject(b: Buffer):
    v, end = b.version()  # TObject is written without a byte count
    unique_id = b.u32()
    bits = b.u32()
    pidf = b.u16() if bits & K_IS_REFERENCED else None
    b.check_end(end, "TObject")
    return {"_class": "TObject", "version": v, "fUniqueID": unique_id, "fBits": bits, "pidf": pidf}


def read_tnamed(b: Buffer):
    v, end = b.version()
    obj = read_tobject(b)
    name, title = b.tstring(), b.tstring()
    b.check_end(end, "TNamed")
    return {"_class": "TNamed", "version": v, "TObject": obj, "fName": name, "fTitle": title}


def read_object_any(b: Buffer, readers):
    """TBufferFile::ReadObjectAny: null / back-reference / [count][class tag][object]."""
    start = b.pos
    word = b.u32()
    if word == 0:
        return None
    if not (word & K_BYTECOUNT_MASK) or word == K_NEW_CLASS_TAG:
        tag, end = word, None  # no byte count in front (old style)
    else:
        end = start + 4 + (word & ~K_BYTECOUNT_MASK)
        tag_pos = b.pos
        tag = b.u32()
    if not (tag & K_CLASS_MASK):  # reference to an object already read in this buffer
        if tag not in b.objects:
            # Points into content that was skipped by byte count (an opaque, custom-streamed object): the
            # target is unknown to a reader without that class's Streamer.
            b.unresolved = getattr(b, "unresolved", 0) + 1
            return {"_unresolved_reference": tag}
        return b.objects[tag]
    if tag == K_NEW_CLASS_TAG:
        cls = b.cstring()
        b.classes[tag_pos + K_MAP_OFFSET] = cls
    else:
        cls = b.classes[tag & ~K_CLASS_MASK]
    if cls not in readers:
        raise NotImplementedError(f"no reader for class {cls}")
    holder = {"_class": cls}
    b.objects[start + K_MAP_OFFSET] = holder  # mapped before its content: self/parent references resolve
    obj = readers[cls](b)
    if isinstance(obj, dict):
        holder.update(obj)
        obj = holder
    else:
        b.objects[start + K_MAP_OFFSET] = obj
    b.check_end(end, f"object of class {cls}")
    return obj


def read_tlist(b: Buffer, readers):
    v, end = b.version()
    tobj = read_tobject(b)
    name = b.tstring()
    n = b.i32()
    items = []
    for _ in range(n):
        obj = read_object_any(b, readers)
        option_len = b.u8()
        if option_len == 255:
            option_len = b.i32()
        option = b.data[b.pos:b.pos + option_len].decode("latin-1")
        b.pos += option_len
        items.append((obj, option))
    b.check_end(end, "TList")
    return {"_class": "TList", "version": v, "fName": name, "items": items, "TObject": tobj}


def read_tobjarray(b: Buffer, readers):
    v, end = b.version()
    read_tobject(b)
    name = b.tstring()
    n = b.i32()
    lower = b.i32()
    items = [read_object_any(b, readers) for _ in range(n)]
    b.check_end(end, "TObjArray")
    return {"_class": "TObjArray", "version": v, "fName": name, "fLowerBound": lower, "items": items}


ELEMENT_EXTRAS = {  # persistent members after the TStreamerElement base, per subclass
    "TStreamerBase": [("fBaseVersion", "i32")],
    "TStreamerBasicType": [],
    "TStreamerBasicPointer": [("fCountVersion", "i32"), ("fCountName", "tstring"), ("fCountClass", "tstring")],
    "TStreamerLoop": [("fCountVersion", "i32"), ("fCountName", "tstring"), ("fCountClass", "tstring")],
    "TStreamerObject": [],
    "TStreamerObjectAny": [],
    "TStreamerObjectPointer": [],
    "TStreamerObjectAnyPointer": [],
    "TStreamerString": [],
    "TStreamerSTL": [("fSTLtype", "i32"), ("fCtype", "i32")],
}


def read_streamer_element_base(b: Buffer):
    v, end = b.version()
    named = read_tnamed(b)
    el = {"name": named["fName"], "title": named["fTitle"], "element_version": v,
          "fType": b.i32(), "fSize": b.i32(), "fArrayLength": b.i32(), "fArrayDim": b.i32()}
    el["fMaxIndex"] = [b.i32() for _ in range(5)]  # version > 1: fixed array of 5, no count
    el["fTypeName"] = b.tstring()
    b.check_end(end, "TStreamerElement")
    return el


def make_element_reader(cls):
    def reader(b: Buffer):
        v, end = b.version()
        if cls == "TStreamerSTLstring":  # derives from TStreamerSTL: its record nests the TStreamerSTL record
            el = make_element_reader("TStreamerSTL")(b)
        else:
            el = read_streamer_element_base(b)
            for name, kind in ELEMENT_EXTRAS[cls]:
                el[name] = getattr(b, kind)()
        el["_class"] = cls
        el["subclass_version"] = v
        if cls in ("TStreamerSTL", "TStreamerSTLstring") and el["fType"] == 500:
            # Written as kStreamer (500) "for forward compatibility"; TStreamerSTL::Streamer maps it back to
            # kSTL (300) or kSTLp (71), plus kOffsetL (20) for fixed arrays.
            el["onfile_fType"] = 500
            el["fType"] = (71 if el["fTypeName"].endswith("*") else 300) + (20 if el["fArrayLength"] > 0 else 0)
        b.check_end(end, cls)
        return el
    return reader


def read_tstreamerinfo(b: Buffer, readers):
    v, end = b.version()
    named = read_tnamed(b)
    checksum = b.u32()
    class_version = b.i32()
    elements = read_object_any(b, readers)
    b.check_end(end, "TStreamerInfo")
    return {"_class": "TStreamerInfo", "version": v, "name": named["fName"], "title": named["fTitle"],
            "fCheckSum": checksum, "fClassVersion": class_version,
            "elements": elements["items"] if elements else []}


def bootstrap_readers():
    """Readers for the classes needed to decode the StreamerInfo record itself (they are not self-described)."""
    readers = {}
    readers["TList"] = lambda b: read_tlist(b, readers)
    readers["TObjArray"] = lambda b: read_tobjarray(b, readers)
    readers["TStreamerInfo"] = lambda b: read_tstreamerinfo(b, readers)
    readers["TObjString"] = read_tobjstring
    readers["TNamed"] = read_tnamed
    for cls in list(ELEMENT_EXTRAS) + ["TStreamerSTLstring"]:
        readers[cls] = make_element_reader(cls)
    readers["TStreamerArtificial"] = make_element_reader("TStreamerObject")
    # ROOT::TSchemaRule records appear in the "listOfRules" list as TObjString in practice (see spec §5.4).
    return readers


def read_tobjstring(b: Buffer):
    v, end = b.version()
    tobj = read_tobject(b)
    s = b.tstring()
    b.check_end(end, "TObjString")
    return {"_class": "TObjString", "version": v, "fString": s, "TObject": tobj}


# ------------------------------------------------------------------------------------------- StreamerInfo-driven

BASIC = {  # TVirtualStreamerInfo::EReadWrite code -> struct format
    1: "b", 2: "h", 3: "i", 4: "q", 5: "f", 8: "d", 11: "B", 12: "H", 13: "I", 14: "Q",
    16: "q", 17: "Q", 18: "?", 6: "i",
}


class StreamerInfoDecoder:
    """Decode a class from the file's own TStreamerInfo (member-by-member, object-wise)."""

    def __init__(self, infos):
        self.infos = {i["name"]: i for i in infos}

    def read(self, b: Buffer, cls: str):
        if cls == "TObject":
            return read_tobject(b)
        if cls == "TString":
            return b.tstring()
        info = self.infos[cls]
        v, end = b.version()
        out = {"_class": cls, "_version": v}
        for el in info["elements"]:
            t, name = el["fType"], el["name"]
            if el["_class"] == "TStreamerBase":
                out[name] = self.read(b, name)
            elif el["_class"] == "TStreamerString" or t == 65:
                out[name] = b.tstring()
            elif t in BASIC and el["fArrayLength"] == 0:
                out[name] = b.unpack(BASIC[t])
            elif 20 < t < 40 and t - 20 in BASIC:  # fixed array of basic type
                out[name] = [b.unpack(BASIC[t - 20]) for _ in range(el["fArrayLength"])]
            elif t == 9:  # Double32_t without range: stored as float
                out[name] = b.f32()
            else:
                raise NotImplementedError(f"{cls}.{name}: element type {t} ({el['_class']})")
        b.check_end(end, cls)
        return out


# ------------------------------------------------------------------------------------------- directory, free list

def read_keys_list(file_bytes: bytes, seek_keys: int):
    """A keys list is never compressed (TDirectoryFile::ReadKeys reads it raw): its payload is ObjLen bytes after
    KeyLen. Its Nbytes is not used: a third-party writer was observed writing an inconsistent one (spec §2.5)."""
    key = parse_key(file_bytes, seek_keys)
    buf = bytes(file_bytes[seek_keys:seek_keys + key.keylen + key.objlen])
    b = Buffer(buf, key.keylen)
    n = b.i32()
    keys = []
    for _ in range(n):
        k = parse_key(buf, b.pos)
        keys.append(k)
        # advance by the PARSED header length, not KeyLen: ROOT 5 wrote KeyLen 4 bytes short for entries of
        # class TDirectoryFile (computed for "TDirectory"); TKey::ReadKeyBuffer parses field by field (spec §2.5)
        p = b.pos + 18 + (16 if k.version > 1000 else 8)
        for _ in range(3):
            _, p = read_tstring(buf, p)
        b.pos = p
    return key, keys


def read_free_segments(file_bytes: bytes, seek_free: int):
    key, buf = read_key_buffer(file_bytes, seek_free)
    b = Buffer(buf, key.keylen)
    segments = []
    while b.pos < len(buf):
        v = b.i16()
        first, last = (b.i64(), b.i64()) if v > 1000 else (b.i32(), b.i32())
        segments.append((v, first, last))
    return segments


# ------------------------------------------------------------------------------------------- TBasket

def read_basket(file_bytes: bytes, offset: int):
    """Return the basket header and the (uncompressed) entry data + entry offsets (if any)."""
    key = parse_key(file_bytes, offset)
    p = offset + (18 + (16 if key.version > 1000 else 8))
    for _ in range(3):  # skip class name, name, title
        _, p = read_tstring(file_bytes, p)
    hb = Buffer(file_bytes, p)
    hdr = {"version": hb.i16(), "fBufferSize": hb.i32(), "fNevBufSize": hb.i32()}
    hdr["fIOBits"] = 0
    if hdr["fNevBufSize"] < 0:  # an I/O-bits byte follows (spec §7.3)
        hdr["fNevBufSize"] = -hdr["fNevBufSize"]
        hdr["fIOBits"] = hb.unpack("B")
    hdr["fNevBuf"], hdr["fLast"], hdr["flag"] = hb.i32(), hb.i32(), hb.unpack("B")
    if hb.pos != offset + key.keylen:
        raise ValueError("basket header does not end at KeyLen")
    payload = file_bytes[offset + key.keylen:offset + key.nbytes]
    data = file_bytes[offset:offset + key.keylen] + unzip_payload(payload, key.objlen)
    offsets = None
    hdr["fDisplacement"] = None
    # Entry offsets exist only for branches with fEntryOffsetLen > 0 (variable-size entries); on disk they
    # follow the entry data, i.e. the uncompressed buffer is longer than fLast (TBasket::ReadBasketBuffers).
    # flag >= 80: no array, the reader regenerates the offsets from the count leaf (kGenerateOffsetMap).
    if len(data) > hdr["fLast"] and hdr["flag"] < 80:
        ob = Buffer(data, hdr["fLast"])
        n = ob.i32()
        offsets = [ob.i32() for _ in range(n)]
        if hdr["fIOBits"] & 1:  # kGenerateOffsetMap without a generator: entry SIZES were stored
            offsets[0] = key.keylen
            for k in range(1, n):
                offsets[k] = (offsets[k] + offsets[k - 1]) & 0xFFFFFFFF
                offsets[k] -= (1 << 32) if offsets[k] >= (1 << 31) else 0
        if ob.pos < len(data):  # a displacement array follows
            m = ob.i32()
            hdr["fDisplacement"] = [ob.i32() for _ in range(m)]
    return key, hdr, data, offsets


# ------------------------------------------------------------------------------------------- minimal writer

def _tstring_bytes(s: str) -> bytes:
    raw = s.encode("latin-1")
    return (bytes([len(raw)]) if len(raw) < 255 else b"\xff" + struct.pack(">i", len(raw))) + raw


def _datime(year=2026, month=1, day=1, hour=0, minute=0, sec=0) -> int:
    return (year - 1995) << 26 | month << 22 | day << 17 | hour << 12 | minute << 6 | sec


def _key_header(nbytes, objlen, keylen, cycle, seek_key, seek_pdir, cls, name, title, datime) -> bytes:
    h = struct.pack(">ihiIhhii", nbytes, 4, objlen, datime, keylen, cycle, seek_key, seek_pdir)
    return h + _tstring_bytes(cls) + _tstring_bytes(name) + _tstring_bytes(title)


def _keylen(cls, name, title) -> int:
    return 26 + len(_tstring_bytes(cls)) + len(_tstring_bytes(name)) + len(_tstring_bytes(title))


def _zip(data: bytes, setting: int) -> bytes:
    """ROOT block framing (spec §3) for a compression setting algorithm*100+level (a bare 1..9 means ZLIB)."""
    if setting == 0:
        return data
    algorithm, level = (setting // 100, setting % 100) if setting >= 100 else (1, setting)
    out = bytearray()
    for i in range(0, len(data), 0xFFFFFF):
        chunk = data[i:i + 0xFFFFFF]
        if algorithm == 1:
            magic, comp = b"ZL\x08", zlib.compress(chunk, level)
        elif algorithm == 2:
            magic, comp = b"XZ\x00", lzma.compress(chunk, format=lzma.FORMAT_XZ, check=lzma.CHECK_CRC32, preset=level)
        elif algorithm == 4:
            block = lz4_py.compress(chunk)
            magic, comp = b"L4\x01", xxhash_py.xxh64(block).to_bytes(8, "big") + block
        elif algorithm == 5:
            magic, comp = b"ZS\x01", _zstd.compress(chunk, level)
        else:
            raise NotImplementedError(f"writing compression algorithm {algorithm}")
        out += magic + len(comp).to_bytes(3, "little") + len(chunk).to_bytes(3, "little") + comp
    return bytes(out) if len(out) < len(data) else data  # keep raw if compression does not help


def _tobject_bytes(bits=0) -> bytes:
    return struct.pack(">hII", 1, 0, bits)


def _with_count(version: int, body: bytes) -> bytes:
    return struct.pack(">Ih", K_BYTECOUNT_MASK | (len(body) + 2), version) + body


def tobjstring_payload(s: str) -> bytes:
    return _with_count(1, _tobject_bytes() + _tstring_bytes(s))


def tnamed_payload(name: str, title: str) -> bytes:
    return _with_count(1, _tobject_bytes() + _tstring_bytes(name) + _tstring_bytes(title))


def empty_tlist_payload(name="") -> bytes:
    return _with_count(5, _tobject_bytes() + _tstring_bytes(name) + struct.pack(">i", 0))


def write_minimal_file(path: str, objects, compress_level=1, fname=None, title="", streamer_info_payload=None):
    """Write a ROOT file holding `objects` = [(class name, key name, key title, payload bytes)].

    Layout: header | TFile key + TNamed + directory record | object keys | StreamerInfo (empty TList) |
    keys list | free segments. Small (32-bit) layout only.
    """
    fname = fname or path.rsplit("/", 1)[-1]
    dt = _datime()
    out = bytearray(100)
    # 1. TFile key at fBEGIN: payload = TNamed(name, title) + directory record (written after we know seeks).
    tfile_keylen = _keylen("TFile", fname, title)
    named = _tstring_bytes(fname) + _tstring_bytes(title)
    dir_len = 2 + 4 + 4 + 4 + 4 + 12 + 18 + 12  # small directory record incl. UUID and 3 padding ints
    nbytes_name = tfile_keylen + len(named)
    tfile_nbytes = tfile_keylen + len(named) + dir_len
    out += bytes(tfile_nbytes)
    # 2. object keys
    keys = []
    for cls, name, ktitle, payload in objects:
        kl = _keylen(cls, name, ktitle)
        zipped = _zip(payload, compress_level)
        seek = len(out)
        hdr = _key_header(kl + len(zipped), len(payload), kl, 1, seek, 100, cls, name, ktitle, dt)
        out += hdr + zipped
        keys.append(hdr)
    # 3. StreamerInfo record: an empty TList (ROOT knows TObjString/TNamed already)
    si_payload = streamer_info_payload if streamer_info_payload is not None else empty_tlist_payload()
    si_kl = _keylen("TList", "StreamerInfo", "Doubly linked list")
    si_seek = len(out)
    si_zipped = _zip(si_payload, compress_level)
    out += _key_header(si_kl + len(si_zipped), len(si_payload), si_kl, 1, si_seek, 100, "TList", "StreamerInfo",
                       "Doubly linked list", dt) + si_zipped
    si_nbytes = si_kl + len(si_zipped)
    # 4. keys list record: Int nkeys + key headers
    kl_payload = struct.pack(">i", len(keys)) + b"".join(keys)
    kl_keylen = _keylen("TFile", fname, title)
    seek_keys = len(out)
    out += _key_header(kl_keylen + len(kl_payload), len(kl_payload), kl_keylen, 1, seek_keys, 100, "TFile", fname,
                       title, dt) + kl_payload
    nbytes_keys = kl_keylen + len(kl_payload)
    # 5. free segments record: one TFree from the end of file to kStartBigFile
    fr_keylen = _keylen("TFile", fname, title)
    seek_free = len(out)
    fr_nbytes = fr_keylen + 10
    end = seek_free + fr_nbytes
    free_payload = struct.pack(">hii", 1, end, K_START_BIG_FILE)
    out += _key_header(fr_nbytes, 10, fr_keylen, 1, seek_free, 100, "TFile", fname, title, dt) + free_payload
    # 6. now fill the TFile key and the directory record
    dir_rec = struct.pack(">hIIiiiii", 5, dt, dt, nbytes_keys, nbytes_name, 100, 0, seek_keys)
    dir_rec += struct.pack(">H", 1) + bytes(16) + bytes(12)
    tkey = _key_header(tfile_nbytes, tfile_nbytes - tfile_keylen, tfile_keylen, 1, 100, 0, "TFile", fname, title, dt)
    out[100:100 + tfile_nbytes] = tkey + named + dir_rec
    # 7. header
    setting = compress_level if compress_level >= 100 or compress_level == 0 else 100 + compress_level
    hdr = b"root" + struct.pack(">iiiiiiiBiii", 62800, 100, end, seek_free, fr_nbytes, 1, nbytes_name, 4,
                                setting, si_seek, si_nbytes)
    hdr += struct.pack(">H", 1) + bytes(16)
    out[0:len(hdr)] = hdr
    with open(path, "wb") as fh:
        fh.write(out)
    return {"end": end, "seek_keys": seek_keys, "seek_info": si_seek, "seek_free": seek_free}


# ------------------------------------------------------------------------------------------- generic (C2) decoder

def split_template_args(s: str):
    """'map<string,vector<int> >' -> ('map', ['string', 'vector<int>'])."""
    s = s.strip()
    if "<" not in s:
        return s, []
    head, inner = s[:s.index("<")], s[s.index("<") + 1:s.rindex(">")]
    args, depth, cur = [], 0, ""
    for ch in inner:
        if ch == "<":
            depth += 1
        elif ch == ">":
            depth -= 1
        if ch == "," and depth == 0:
            args.append(cur.strip())
            cur = ""
        else:
            cur += ch
    if cur.strip():
        args.append(cur.strip())
    return head.replace("std::", ""), args


BASIC_NAMES = {
    "char": "b", "Char_t": "b", "signed char": "b", "unsigned char": "B", "UChar_t": "B", "short": "h",
    "Short_t": "h", "unsigned short": "H", "UShort_t": "H", "int": "i", "Int_t": "i", "unsigned int": "I",
    "UInt_t": "I", "long": "q", "Long_t": "q", "unsigned long": "Q", "ULong_t": "Q", "long long": "q",
    "Long64_t": "q", "unsigned long long": "Q", "ULong64_t": "Q", "float": "f", "Float_t": "f", "double": "d",
    "Double_t": "d", "bool": "?", "Bool_t": "?", "Double32_t": "f", "Float16_t": "f",
}
ARRAY_CLASSES = {"TArrayC": "b", "TArrayS": "h", "TArrayI": "i", "TArrayL": "q", "TArrayL64": "q",
                 "TArrayF": "f", "TArrayD": "d"}


def _parse_range(title: str):
    """'[xmin,xmax(,nbits)]' at the start of a Double32_t/Float16_t comment, or None."""
    import re
    m = re.match(r"\s*\[([^\]]*)\]\s*(\[[^\]]*\])?", title or "")
    if not m:
        return None
    txt = m.group(2) or m.group(1)  # a dimension "[fN]" may come first
    parts = [p.strip() for p in txt.strip("[]").split(",")]
    if len(parts) < 2:
        return None

    def val(p):
        import math
        return {"pi": math.pi, "2*pi": 2 * math.pi, "twopi": 2 * math.pi, "pi/2": math.pi / 2,
                "pi/4": math.pi / 4}.get(p.lower(), None) if not _isnum(p) else float(p)
    lo, hi = val(parts[0]), val(parts[1])
    nbits = int(parts[2]) if len(parts) > 2 else 32
    return lo, hi, nbits


def _isnum(p):
    try:
        float(p)
        return True
    except ValueError:
        return False


class GenericDecoder:
    """Decode any object from the file's own TStreamerInfo, with hand-written readers only for classes whose
    Streamer is custom (spec §6.6 / Appendix A). Records what it had to skip via byte counts."""

    def __init__(self, infos):
        self.infos = {i["name"]: i for i in infos}
        self.skipped = []  # (class, member, reason)
        self.used_classes = set()
        self.ok_classes = set()  # classes decoded through their TStreamerInfo with the byte count matching
        dec = self

        class Readers(dict):
            def __contains__(self, k):
                return True

            def __missing__(self, cls):
                return lambda b: dec.object(b, cls)
        self.readers = Readers()
        self.hand = {
            "TObject": lambda b: read_tobject(b),
            "TString": lambda b: b.tstring(),
            "TList": lambda b: read_tlist(b, self.readers),
            "THashList": lambda b: read_tlist(b, self.readers),
            "TObjArray": lambda b: read_tobjarray(b, self.readers),
            "TClonesArray": self._clones,
            "TMap": self._map,
            "TRefArray": self._refarray,
            "TDatime": lambda b: b.u32(),
            "TBasket": self._basket,
            "TRef": self._tref,
        }
        for name, code in ARRAY_CLASSES.items():
            self.hand[name] = (lambda c: lambda b: [b.unpack(c) for _ in range(b.i32())])(code)

    # -- classes -----------------------------------------------------------------------------------------
    def object(self, b, cls):
        cls = cls.strip()
        self.used_classes.add(cls)
        if cls in self.hand:
            return self.hand[cls](b)
        if split_template_args(cls)[0] in ("vector", "list", "deque", "set", "multiset", "map", "multimap",
                                            "unordered_set", "unordered_multiset", "unordered_map",
                                            "unordered_multimap") and cls not in self.infos:
            return self.collection_body(b, cls)  # top-level STL object: body only, no header
        info = self.infos.get(cls)
        if info is None:
            # Class with a custom Streamer and no TStreamerInfo in the file: opaque. Skip it with its byte count.
            start = b.pos
            v, end = b.version()
            if end is None:
                raise NotImplementedError(f"no TStreamerInfo, no hand-written reader and no byte count for {cls!r}")
            self.skipped.append((cls, "*", "custom Streamer without TStreamerInfo: whole object skipped"))
            b.pos = end
            return {"_class": cls, "_opaque": True}
        start = b.pos
        v, end = b.version()
        if v <= 0 and end is not None and end - start - 4 >= 6:
            b.u32()  # class checksum of a foreign (no ClassDef) class
        out = {"_class": cls, "_version": v}
        body = b.pos
        try:
            for el in info["elements"]:
                val = self.member(b, el, out, cls)
                out[el["name"]] = val
                if el["_class"] == "TStreamerBase" and isinstance(val, dict):
                    for k2, v2 in val.items():  # base members are visible to //[n] counters of derived classes
                        out.setdefault(k2, v2)
            b.check_end(end, cls)
        except (ValueError, NotImplementedError, KeyError, struct.error) as err:
            if end is None:
                raise
            # The class has a custom Streamer whose bytes do not follow its TStreamerInfo (nothing on disk
            # says so): fall back to the byte count, as ROOT's CheckByteCount would.
            self.skipped.append((cls, "*", f"layout does not match TStreamerInfo ({type(err).__name__}); "
                                            f"object skipped by byte count"))
            b.pos = end
            return {"_class": cls, "_opaque": True}
        self.ok_classes.add(cls)
        return out

    def any(self, b):
        return read_object_any(b, self.readers)

    # -- members -----------------------------------------------------------------------------------------
    def member(self, b, el, ctx, owner):
        t, name, tn, kind = el["fType"], el["name"], el["fTypeName"], el["_class"]
        if kind == "TStreamerBase":
            return self.object(b, name)
        if kind in ("TStreamerSTL", "TStreamerSTLstring") or t in (300, 320, 71, 91, 365):
            return self.stl_member(b, el, owner)
        if t in BASIC and el["fArrayLength"] == 0:
            return b.unpack(BASIC[t])
        if t == 9 and el["fArrayLength"] == 0:
            return self.double32(b, el)
        if t == 19 and el["fArrayLength"] == 0:
            return self.float16(b, el)
        if 20 < t < 40:
            base = t - 20
            n = el["fArrayLength"]
            if base == 9:
                return [self.double32(b, el) for _ in range(n)]
            if base == 19:
                return [self.float16(b, el) for _ in range(n)]
            if base == 1 and tn in ("char", "Char_t") and False:
                pass
            return [b.unpack(BASIC[base]) for _ in range(n)]
        if 40 < t < 60:  # pointer to basic array //[n]: 1-byte flag, then n values
            flag = b.u8()
            if not flag:
                return None
            n = ctx.get(el.get("fCountName"))
            if n is None:
                raise ValueError(f"{owner}.{name}: counter {el.get('fCountName')} not decoded yet")
            base = t - 40
            reps = max(1, el["fArrayLength"])
            vals = []
            for _ in range(reps):
                if base == 9:
                    vals += [self.double32(b, el) for _ in range(n)]
                elif base == 19:
                    vals += [self.float16(b, el) for _ in range(n)]
                else:
                    vals += [b.unpack(BASIC[base]) for _ in range(n)]
            return vals
        if t == 65 and el["fArrayLength"] == 0:
            return b.tstring()
        if t == 66:
            return read_tobject(b)
        if t == 67:
            return read_tnamed(b)
        if t in (85, 86, 87):  # arrays of TString/TObject/TNamed inside one [count][version] wrapper
            _, end = b.version()
            rd = {85: lambda: b.tstring(), 86: lambda: read_tobject(b), 87: lambda: read_tnamed(b)}[t]
            vals = [rd() for _ in range(el["fArrayLength"])]
            b.check_end(end, f"{owner}.{name}")
            return vals
        if t in (61, 62):
            return self.object(b, tn)
        if t in (81, 82):
            return [self.object(b, tn) for _ in range(el["fArrayLength"])]
        if t in (63, 68):
            return self.object(b, tn.rstrip("*").strip())
        if t in (83, 88):
            return [self.object(b, tn.rstrip("*").strip()) for _ in range(el["fArrayLength"])]
        if t in (64, 69):
            return self.any(b)
        if t in (84, 89):
            return [self.any(b) for _ in range(el["fArrayLength"])]
        if t == 70:
            return self.object(b, tn.rstrip("*").strip()) if b.u8() else None
        if t in (500, 501):  # custom-streamed member: opaque, wrapped in [count][version]
            _, end = b.version()
            if end is None:
                raise ValueError(f"{owner}.{name}: custom-streamed member without byte count")
            self.skipped.append((owner, name, f"custom streamer member ({tn})"))
            b.pos = end
            return "<skipped>"
        raise NotImplementedError(f"{owner}.{name}: element type {t} ({kind}, {tn})")

    def double32(self, b, el):
        rng = _parse_range(el["title"])
        if not rng or (rng[0] == rng[1] == 0 and len(el["title"].split(",")) < 3):
            return b.f32()
        lo, hi, nbits = rng
        if lo == 0 and hi == 0:  # truncated mantissa: UChar exponent + UShort mantissa
            b.u8()
            b.u16()
            return "<truncated>"
        return lo + b.u32() / ((1 << nbits) / (hi - lo)) if hi != lo else b.u32()

    def float16(self, b, el):
        rng = _parse_range(el["title"])
        if rng and not (rng[0] == 0 and rng[1] == 0):
            return b.u32()
        b.u8()
        b.u16()
        return "<truncated>"

    # -- STL -----------------------------------------------------------------------------------------------
    def stl_member(self, b, el, owner):
        tn = el["fTypeName"].strip()
        if tn in ("string", "std::string") or el["fType"] == 365:
            return b.tstring()
        if tn.endswith("*"):  # pointer to collection: tagged pointer
            return self.any(b)
        reps = max(1, el["fArrayLength"])
        out = []
        for _ in range(reps):
            v, end = b.version()
            if v & 0x4000:
                self.skipped.append((owner, el["name"], f"member-wise collection {tn}"))
                b.pos = end
                out.append("<memberwise skipped>")
                continue
            out.append(self.collection_body(b, tn))
            b.check_end(end, f"{owner}.{el['name']} ({tn})")
        return out[0] if reps == 1 else out

    def collection_body(self, b, tn):
        head, args = split_template_args(tn)
        n = b.i32()
        if head in ("map", "multimap", "unordered_map", "unordered_multimap"):
            return [(self.value(b, args[0]), self.value(b, args[1])) for _ in range(n)]
        if head == "bitset":
            raise NotImplementedError("bitset")
        elem = args[0]
        return [self.value(b, elem) for _ in range(n)]

    def value(self, b, tn):
        tn = tn.strip()
        if tn in BASIC_NAMES:
            return b.unpack(BASIC_NAMES[tn])
        if tn in ("string", "std::string", "TString"):
            return b.tstring()
        if tn.endswith("*"):
            return self.any(b)
        head, args = split_template_args(tn)
        if head in ("vector", "list", "deque", "set", "multiset", "unordered_set", "unordered_multiset", "map",
                    "multimap", "unordered_map", "unordered_multimap", "ROOT::VecOps::RVec"):
            return self.collection_body(b, tn)  # nested collection: no extra header
        if head == "pair":
            return (self.value(b, args[0]), self.value(b, args[1]))
        return self.object(b, tn)

    # -- hand-written collections ----------------------------------------------------------------------------
    def _clones(self, b):
        v, end = b.version()
        tobj = read_tobject(b)
        b.tstring()  # name
        clsver = b.tstring()  # "Class;version"
        n = b.i32()
        b.i32()  # lower bound
        cls = clsver.split(";")[0]
        items = []
        if tobj["fBits"] & 0x1000:  # kBypassStreamer: member-wise via the element class's TStreamerInfo
            info = self.infos[cls]
            objs = [{} for _ in range(n)]
            for el in info["elements"]:
                for o in objs:
                    o[el["name"]] = self.member(b, el, o, cls)
            items = objs
        else:
            for _ in range(n):
                items.append(self.object(b, cls) if b.u8() else None)
        b.check_end(end, "TClonesArray")
        return {"_class": "TClonesArray", "class": clsver, "items": items}

    def _map(self, b):
        v, end = b.version()
        read_tobject(b)
        b.tstring()
        n = b.i32()
        pairs = [(self.any(b), self.any(b)) for _ in range(n)]
        b.check_end(end, "TMap")
        return {"_class": "TMap", "pairs": pairs}

    def _refarray(self, b):
        v, end = b.version()
        read_tobject(b)
        b.tstring()
        n = b.i32()
        b.i32()
        b.u16()
        uids = [b.u32() for _ in range(n)]
        b.check_end(end, "TRefArray")
        return {"_class": "TRefArray", "uids": uids}

    def _tref(self, b):
        tobj = read_tobject(b)
        return {"_class": "TRef", "uid": tobj["fUniqueID"],
                "uuid" if tobj["fBits"] & 0x20 else "pidf": b.tstring() if tobj["fBits"] & 0x20 else b.u16()}

    def _basket(self, b):
        """TBasket embedded in a TTree (unflushed): TKey::Streamer + basket header + fLast bytes (§7.3)."""
        nbytes, kv = b.i32(), b.i16()
        b.i32(), b.u32()
        keylen = b.i16()
        b.i16()
        if kv > 1000:
            b.i64(), b.i64()
        else:
            b.i32(), b.i32()
        b.tstring(), b.tstring(), b.tstring()
        bv, bufsize, nevbufsize, nevbuf, last = b.i16(), b.i32(), b.i32(), b.i32(), b.i32()
        flag = b.unpack("b")
        if flag and flag % 10 != 2 and flag < 80:
            n = b.i32()
            b.pos += 4 * n
            if flag > 40:
                n = b.i32()
                b.pos += 4 * n
        if flag == 1 or flag > 10:
            b.pos += last
        return {"_class": "TBasket", "fNevBuf": nevbuf, "fLast": last, "flag": flag}


# ------------------------------------------------------------------------------------------- general file builder

class FileBuilder:
    """Sequential ROOT file writer (spec §10): header, TFile key + directory, any number of keys (listed in the
    top directory or hidden, e.g. TBasket / RBlob records), StreamerInfo, keys list, free segments.
    Small (32-bit) layout; basket keys use the 1000+ key version as ROOT does (spec §2.2)."""

    def __init__(self, path, fname=None, title="", compress=101):
        self.path, self.fname, self.title, self.compress = path, fname or path.rsplit("/", 1)[-1], title, compress
        self.dt = _datime()
        self.out = bytearray(100)
        self.tfile_keylen = _keylen("TFile", self.fname, title)
        self.named = _tstring_bytes(self.fname) + _tstring_bytes(title)
        self.nbytes_name = self.tfile_keylen + len(self.named)
        self.tfile_nbytes = self.nbytes_name + 60
        self.out += bytes(self.tfile_nbytes)
        self.listed = []  # key headers for the keys list

    @property
    def pos(self):
        return len(self.out)

    def add_key(self, cls, name, title, payload, cycle=1, listed=True):
        kl = _keylen(cls, name, title)
        zipped = _zip(payload, self.compress)
        seek = self.pos
        hdr = _key_header(kl + len(zipped), len(payload), kl, cycle, seek, 100, cls, name, title, self.dt)
        self.out += hdr + zipped
        if listed:
            self.listed.append(hdr)
        return seek, kl, kl + len(zipped)

    def keylen_for(self, cls, name, title):
        return _keylen(cls, name, title)

    def add_basket(self, branch_name, tree_name, entry_data, nevbuf, nevbufsize, offsets=None, buffer_size=32000):
        """A TBasket record (spec §7.3): 1004-version key header + basket header inside KeyLen, then the compressed
        (entry data + optional Int32 count + entry offsets). offsets are relative to the entry data; they are
        converted to absolute positions (KeyLen + offset) and a trailing 0 is appended, as ROOT writes them."""
        strings = _tstring_bytes("TBasket") + _tstring_bytes(branch_name) + _tstring_bytes(tree_name)
        keylen = 18 + 16 + len(strings) + 19
        last = keylen + len(entry_data)
        payload = bytes(entry_data)
        if offsets is not None:
            absolute = [keylen + o for o in offsets] + [0]
            payload += struct.pack(">i", len(absolute)) + b"".join(struct.pack(">i", o) for o in absolute)
        zipped = _zip(payload, self.compress)
        seek = self.pos
        nbytes = keylen + len(zipped)
        hdr = struct.pack(">ihiIhhqq", nbytes, 1004, len(payload), self.dt, keylen, 0, seek, 100) + strings
        hdr += struct.pack(">hiiiib", 3, max(buffer_size, last), nevbufsize, nevbuf, last, 0)
        assert len(hdr) == keylen
        self.out += hdr + zipped
        return {"seek": seek, "nbytes": nbytes, "keylen": keylen, "objlen": len(payload), "last": last}

    def close(self, streamer_info_payload=None):
        si_payload = streamer_info_payload if streamer_info_payload is not None else empty_tlist_payload()
        si_seek, si_kl, si_nbytes = self.add_key("TList", "StreamerInfo", "Doubly linked list", si_payload,
                                                 listed=False)
        kl_payload = struct.pack(">i", len(self.listed)) + b"".join(self.listed)
        kl_keylen = _keylen("TFile", self.fname, self.title)
        seek_keys = self.pos
        self.out += _key_header(kl_keylen + len(kl_payload), len(kl_payload), kl_keylen, 1, seek_keys, 100, "TFile",
                                self.fname, self.title, self.dt) + kl_payload
        nbytes_keys = kl_keylen + len(kl_payload)
        fr_keylen = _keylen("TFile", self.fname, self.title)
        seek_free = self.pos
        fr_nbytes = fr_keylen + 10
        end = seek_free + fr_nbytes
        self.out += _key_header(fr_nbytes, 10, fr_keylen, 1, seek_free, 100, "TFile", self.fname, self.title,
                                self.dt) + struct.pack(">hii", 1, end, K_START_BIG_FILE)
        dir_rec = struct.pack(">hIIiiiii", 5, self.dt, self.dt, nbytes_keys, self.nbytes_name, 100, 0, seek_keys)
        dir_rec += struct.pack(">H", 1) + bytes(16) + bytes(12)
        tkey = _key_header(self.tfile_nbytes, self.tfile_nbytes - self.tfile_keylen, self.tfile_keylen, 1, 100, 0,
                           "TFile", self.fname, self.title, self.dt)
        self.out[100:100 + self.tfile_nbytes] = tkey + self.named + dir_rec
        hdr = b"root" + struct.pack(">iiiiiiiBiii", 64200, 100, end, seek_free, fr_nbytes, 1, self.nbytes_name, 4,
                                    self.compress, si_seek, si_nbytes)
        hdr += struct.pack(">H", 1) + bytes(16)
        self.out[0:len(hdr)] = hdr
        with open(self.path, "wb") as fh:
            fh.write(self.out)
        return end
