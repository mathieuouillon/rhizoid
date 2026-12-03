"""Pure-Python reader for the classic ROOT file container (no ROOT import).

Layouts follow the specification block at the top of ROOT's io/io/src/TFile.cxx
(v6-42-00), TFile::Init / TFile::WriteHeader, TKey::FillBuffer / TKey::ReadKeyBuffer
and TDirectoryFile::FillBuffer. Every integer in these records is big-endian.
"""

import struct
from dataclasses import dataclass, field

K_BEGIN = 100  # kBEGIN in TFile.cxx
K_START_BIG_FILE = 2_000_000_000  # TFile::kStartBigFile
LARGE_FILE_VERSION_OFFSET = 1_000_000  # fVersion >= 1000000 => 8-byte pointers
LARGE_KEY_VERSION_OFFSET = 1000  # TKey/TDirectory version > 1000 => 8-byte pointers


@dataclass
class FileHeader:
    magic: bytes
    version: int
    begin: int
    end: int
    seek_free: int
    nbytes_free: int
    nfree: int
    nbytes_name: int
    units: int
    compress: int
    seek_info: int
    nbytes_info: int
    uuid_version: int
    uuid: bytes
    large: bool

    @property
    def root_version(self) -> int:
        return self.version - LARGE_FILE_VERSION_OFFSET if self.large else self.version


def parse_file_header(buf: bytes) -> FileHeader:
    """Parse the header from the first bytes of a file (at least 75 bytes for large files)."""
    magic = buf[0:4]
    version, begin = struct.unpack_from(">ii", buf, 4)
    large = version >= LARGE_FILE_VERSION_OFFSET
    if not large:
        end, seek_free, nbytes_free, nfree, nbytes_name = struct.unpack_from(">iiiii", buf, 12)
        units = buf[32]
        compress, seek_info, nbytes_info = struct.unpack_from(">iii", buf, 33)
        uuid_off = 45
    else:
        end, seek_free = struct.unpack_from(">qq", buf, 12)
        nbytes_free, nfree, nbytes_name = struct.unpack_from(">iii", buf, 28)
        units = buf[40]
        compress, = struct.unpack_from(">i", buf, 41)
        seek_info, = struct.unpack_from(">q", buf, 45)
        nbytes_info, = struct.unpack_from(">i", buf, 53)
        uuid_off = 57
    uuid_version, = struct.unpack_from(">H", buf, uuid_off)
    uuid = bytes(buf[uuid_off + 2:uuid_off + 18])
    return FileHeader(magic, version, begin, end, seek_free, nbytes_free, nfree, nbytes_name, units,
                      compress, seek_info, nbytes_info, uuid_version, uuid, large)


def read_tstring(buf: bytes, pos: int):
    """TString on-disk form: 1-byte length, or 255 followed by a 4-byte big-endian length."""
    n = buf[pos]
    pos += 1
    if n == 255:
        n, = struct.unpack_from(">i", buf, pos)
        pos += 4
    return buf[pos:pos + n].decode("latin-1"), pos + n


def decode_datime(d: int) -> str:
    """TDatime packing: (year-1995)<<26 | month<<22 | day<<17 | hour<<12 | min<<6 | sec."""
    year = (d >> 26) + 1995
    month = (d << 6 & 0xFFFFFFFF) >> 28
    day = (d << 10 & 0xFFFFFFFF) >> 27
    hour = (d << 15 & 0xFFFFFFFF) >> 27
    minute = (d << 20 & 0xFFFFFFFF) >> 26
    sec = (d << 26 & 0xFFFFFFFF) >> 26
    return f"{year:04d}-{month:02d}-{day:02d} {hour:02d}:{minute:02d}:{sec:02d}"


@dataclass
class KeyHeader:
    offset: int
    nbytes: int
    version: int
    objlen: int
    datime: int
    keylen: int
    cycle: int
    seek_key: int
    seek_pdir: int
    class_name: str
    name: str
    title: str

    @property
    def large(self) -> bool:
        return self.version > LARGE_KEY_VERSION_OFFSET

    @property
    def compressed(self) -> bool:
        return self.nbytes - self.keylen < self.objlen


def parse_key(buf: bytes, pos: int) -> KeyHeader:
    nbytes, version, objlen, datime, keylen, cycle = struct.unpack_from(">ihiIhh", buf, pos)
    p = pos + 18
    if version > LARGE_KEY_VERSION_OFFSET:
        seek_key, seek_pdir = struct.unpack_from(">qq", buf, p)
        p += 16
    else:
        seek_key, seek_pdir = struct.unpack_from(">ii", buf, p)
        p += 8
    class_name, p = read_tstring(buf, p)
    name, p = read_tstring(buf, p)
    title, p = read_tstring(buf, p)
    return KeyHeader(pos, nbytes, version, objlen, datime, keylen, cycle, seek_key, seek_pdir,
                     class_name, name, title)


@dataclass
class DirectoryRecord:
    version: int
    datime_c: int
    datime_m: int
    nbytes_keys: int
    nbytes_name: int
    seek_dir: int
    seek_parent: int
    seek_keys: int
    uuid_version: int


def parse_directory_record(buf: bytes, pos: int) -> DirectoryRecord:
    version, datime_c, datime_m, nbytes_keys, nbytes_name = struct.unpack_from(">hIIii", buf, pos)
    p = pos + 18
    if version > LARGE_KEY_VERSION_OFFSET:
        seek_dir, seek_parent, seek_keys = struct.unpack_from(">qqq", buf, p)
        p += 24
    else:
        seek_dir, seek_parent, seek_keys = struct.unpack_from(">iii", buf, p)
        p += 12
    uuid_version, = struct.unpack_from(">H", buf, p)
    return DirectoryRecord(version, datime_c, datime_m, nbytes_keys, nbytes_name, seek_dir,
                           seek_parent, seek_keys, uuid_version)


@dataclass
class Record:
    """One entry of a linear walk: a key, or a free gap (negative Nbytes on disk)."""
    offset: int
    nbytes: int
    key: KeyHeader | None = None
    gap: bool = False


def walk_records(buf: bytes, header: FileHeader) -> list[Record]:
    """Walk the file linearly from fBEGIN to fEND, as TFile::Map does."""
    out: list[Record] = []
    pos = header.begin
    while pos < header.end:
        nbytes, = struct.unpack_from(">i", buf, pos)
        if nbytes < 0:  # deleted record: a gap of -nbytes bytes
            out.append(Record(pos, -nbytes, gap=True))
            pos += -nbytes
            continue
        if nbytes == 0:
            raise ValueError(f"zero-length record at {pos}")
        try:
            key = parse_key(buf, pos)
        except Exception:  # noqa: BLE001  (not a key header: the caller decides)
            key = KeyHeader(pos, nbytes, 0, 0, 0, 0, 0, -1, 0, "", "", "")
        out.append(Record(pos, nbytes, key=key))
        pos += nbytes
    return out


def compression_block_headers(payload: bytes) -> list[tuple[bytes, int, int]]:
    """Split a compressed key payload into its 9-byte block headers (RZip.cxx, HDRSIZE 9)."""
    blocks = []
    p = 0
    while p + 9 <= len(payload):
        magic = payload[p:p + 3]
        c = payload[p + 3] | payload[p + 4] << 8 | payload[p + 5] << 16
        u = payload[p + 6] | payload[p + 7] << 8 | payload[p + 8] << 16
        blocks.append((magic, c, u))
        p += 9 + c
    return blocks
