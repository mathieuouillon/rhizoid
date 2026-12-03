#!/usr/bin/env python3
"""Test 1: raw TFile header and TKey wire format, parsed with `struct`, then cross-checked with ROOT.

Run from any directory:   python3 format/tests/verify_binary_layout.py
Writes build/layout_test.root next to this script. Exit status is the number of failed checks.

Order of operations, so the parser is shown not to depend on ROOT:
  1. a child Python process imports ROOT and writes the test file;
  2. this process parses the file with `struct` only (rootfile_layout.py);
  3. only then does this process import ROOT and compare.
"""

import os
import re
import struct
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
BUILD = os.path.join(HERE, "build")
FNAME = os.path.join(BUILD, "layout_test.root")
sys.path.insert(0, HERE)

import rootfile_layout as rl  # noqa: E402  (pure Python, no ROOT)

FAILS = 0


def check(label, ok, detail=""):
    global FAILS
    FAILS += 0 if ok else 1
    print(f"[{'PASS' if ok else 'FAIL'}] {label}" + (f"  ({detail})" if detail else ""))


WRITER = r"""
import ROOT, sys
f = ROOT.TFile.Open(sys.argv[1], "RECREATE")
h = ROOT.TH1F("h1", "a histogram", 20, -5., 5.)
r = ROOT.TRandom3(42)
for _ in range(1000):
    h.Fill(r.Gaus())
h.Write()
t = ROOT.TTree("events", "an event tree")
import array
x = array.array("f", [0.])
n = array.array("i", [0])
t.Branch("x", x, "x/F")
t.Branch("n", n, "n/I")
for i in range(500):
    x[0] = r.Uniform(); n[0] = i
    t.Fill()
t.Write()
d = f.mkdir("subdir", "a sub directory")
d.cd()
p = ROOT.TParameter("double")("par", 2.5)
p.Write()
f.Close()
"""


def main():
    os.makedirs(BUILD, exist_ok=True)
    print("== Step 1: write the test file in a child process")
    subprocess.run([sys.executable, "-c", WRITER, FNAME], check=True)
    print(f"wrote {FNAME} ({os.path.getsize(FNAME)} bytes)")

    print("\n== Step 2: parse with struct only (ROOT not imported in this process yet)")
    check("ROOT is not imported before parsing", "ROOT" not in sys.modules)
    with open(FNAME, "rb") as fh:
        buf = fh.read()
    hdr = rl.parse_file_header(buf)
    print(f"header bytes 0..63: {buf[:64].hex(' ')}")
    for name in ("magic", "version", "begin", "end", "seek_free", "nbytes_free", "nfree", "nbytes_name", "units",
                 "compress", "seek_info", "nbytes_info", "uuid_version"):
        print(f"  {name:13s} = {getattr(hdr, name)}")
    check("magic == b'root'", hdr.magic == b"root", repr(hdr.magic))
    check("fBEGIN == 100 (kBEGIN)", hdr.begin == rl.K_BEGIN, str(hdr.begin))
    check("small layout: fVersion < 1000000", not hdr.large, str(hdr.version))
    check("small layout: fUnits == 4", hdr.units == 4, str(hdr.units))
    check("fEND == file size", hdr.end == len(buf), f"{hdr.end} vs {len(buf)}")
    check("reserved bytes 96..99 are zero", buf[96:100] == b"\0\0\0\0", buf[96:100].hex())
    check("fCompress == 101 (TFile default ZLIB-1)", hdr.compress == 101, str(hdr.compress))
    check("big-endian: fBEGIN raw bytes are 00 00 00 64", buf[8:12] == b"\x00\x00\x00\x64", buf[8:12].hex())

    # Large-file layout: no 2 GB file is written; a synthetic header exercises the 8-byte offsets.
    syn = bytearray(100)
    syn[0:4] = b"root"
    struct.pack_into(">ii", syn, 4, 1_064_200, 100)
    struct.pack_into(">qq", syn, 12, 3_000_000_123, 2_999_999_000)
    struct.pack_into(">iii", syn, 28, 77, 1, 70)
    syn[40] = 8
    struct.pack_into(">i", syn, 41, 505)
    struct.pack_into(">q", syn, 45, 2_500_000_000)
    struct.pack_into(">i", syn, 53, 4321)
    struct.pack_into(">H", syn, 57, 1)
    big = rl.parse_file_header(bytes(syn))
    check("synthetic large header: fVersion >= 1000000 selects 8-byte layout",
          big.large and big.root_version == 64200 and big.end == 3_000_000_123 and big.seek_info == 2_500_000_000
          and big.units == 8 and big.compress == 505 and big.nbytes_info == 4321,
          f"end={big.end} seek_info={big.seek_info} units={big.units}")

    print("\n== Step 2b: the TFile key and top directory record at fBEGIN")
    top = rl.parse_key(buf, hdr.begin)
    print(f"  key@{top.offset}: nbytes={top.nbytes} version={top.version} objlen={top.objlen} keylen={top.keylen}"
          f" cycle={top.cycle} seekkey={top.seek_key} seekpdir={top.seek_pdir} class={top.class_name!r}"
          f" name={top.name!r} datime={rl.decode_datime(top.datime)}")
    check("first key is class TFile", top.class_name == "TFile", top.class_name)
    check("first key SeekKey == fBEGIN", top.seek_key == hdr.begin, str(top.seek_key))
    # TFile::Init: the directory record starts at fBEGIN + fNbytesName (key header + TNamed).
    d = rl.parse_directory_record(buf, hdr.begin + hdr.nbytes_name)
    print(f"  dir@{hdr.begin + hdr.nbytes_name}: {d}")
    check("top directory fSeekDir == fBEGIN", d.seek_dir == hdr.begin, str(d.seek_dir))
    check("top directory fSeekParent == 0", d.seek_parent == 0, str(d.seek_parent))
    check("top directory fNbytesName == header fNbytesName", d.nbytes_name == hdr.nbytes_name)
    check("TDirectoryFile record version is 5 (small)", d.version == 5, str(d.version))

    print("\n== Step 2c: linear walk of every record from fBEGIN to fEND")
    records = rl.walk_records(buf, hdr)
    by_offset = {}
    for rec in records:
        if rec.gap:
            print(f"  @{rec.offset:<6d} GAP of {rec.nbytes} bytes")
            continue
        k = rec.key
        by_offset[k.offset] = k
        blocks = rl.compression_block_headers(buf[k.offset + k.keylen:k.offset + k.nbytes]) if k.compressed else []
        algos = sorted({b[0].decode("latin-1") for b in blocks})
        print(f"  @{k.offset:<6d} N={k.nbytes:<6d} v={k.version:<4d} keylen={k.keylen:<3d} objlen={k.objlen:<6d}"
              f" cycle={k.cycle} {k.class_name:<16s} {k.name:<14s} blocks={algos}")
    check("walk ends exactly at fEND", sum(r.nbytes for r in records) + hdr.begin == hdr.end)
    check("every key's SeekKey equals its own offset", all(k.seek_key == off for off, k in by_offset.items()))
    check("non-basket key versions are 4 (TKey::Class_Version, small file)",
          all(k.version == 4 for k in by_offset.values() if k.class_name != "TBasket"))
    # TBasket::TBasket does `fVersion += 1000` unconditionally (tree/tree/src/TBasket.cxx), so basket keys
    # always carry 8-byte SeekKey/SeekPdir, even in a small file.
    check("TBasket key versions are 1004 (always the 8-byte form)",
          all(k.version == 1004 for k in by_offset.values() if k.class_name == "TBasket"))
    check("record at fSeekInfo is the StreamerInfo TList",
          by_offset.get(hdr.seek_info) is not None and by_offset[hdr.seek_info].name == "StreamerInfo"
          and by_offset[hdr.seek_info].class_name == "TList")
    check("record at fSeekFree is the free-segments record",
          hdr.seek_free in by_offset and by_offset[hdr.seek_free].nbytes == hdr.nbytes_free)
    check("record at fSeekInfo has Nbytes == fNbytesInfo", by_offset[hdr.seek_info].nbytes == hdr.nbytes_info)
    classes = {k.class_name for k in by_offset.values()}
    check("file holds TH1F, TTree, TBasket, TDirectory and TParameter<double> keys",
          {"TH1F", "TTree", "TBasket", "TParameter<double>"} <= classes and "TDirectory" in classes,
          ", ".join(sorted(classes)))
    zl = [k for k in by_offset.values() if k.compressed]
    check("compressed payloads start with the ZLIB block magic 'ZL\\x08'",
          all(rl.compression_block_headers(buf[k.offset + k.keylen:k.offset + k.nbytes])[0][0] == b"ZL\x08"
              for k in zl), f"{len(zl)} compressed keys")

    print("\n== Step 3: import ROOT and cross-check")
    import ROOT  # noqa: E402

    f = ROOT.TFile.Open(FNAME, "READ")
    pairs = [("GetVersion", hdr.version), ("GetBEGIN", hdr.begin), ("GetEND", hdr.end),
             ("GetSeekFree", hdr.seek_free), ("GetNbytesFree", hdr.nbytes_free), ("GetSeekInfo", hdr.seek_info),
             ("GetNbytesInfo", hdr.nbytes_info), ("GetCompressionSettings", hdr.compress),
             ("GetSeekKeys", d.seek_keys), ("GetSeekDir", d.seek_dir)]
    for meth, mine in pairs:
        theirs = int(getattr(f, meth)())
        check(f"TFile::{meth}() == parsed", theirs == mine, f"{theirs} vs {mine}")
    uuid_hex = hdr.uuid.hex()
    root_uuid = str(f.GetUUID().AsString()).replace("-", "")
    check("TFile::GetUUID() == parsed fUUID", root_uuid == uuid_hex, root_uuid)

    for key in list(f.GetListOfKeys()) + list(f.Get("subdir").GetListOfKeys()):
        mine = by_offset.get(int(key.GetSeekKey()))
        # A subdirectory is written with class name "TDirectory"; TKey reports it as "TDirectoryFile".
        raw_class = mine.class_name if mine else None
        mem_class = str(key.GetClassName())
        same_class = raw_class == mem_class or (raw_class == "TDirectory" and mem_class == "TDirectoryFile")
        ok = mine is not None and same_class and (mine.nbytes, mine.objlen, mine.keylen, mine.cycle, mine.name) == (
            key.GetNbytes(), key.GetObjlen(), key.GetKeylen(), key.GetCycle(), key.GetName())
        check(f"TKey {key.GetName()};{key.GetCycle()} matches the raw record at {key.GetSeekKey()}", ok,
              f"raw class {raw_class!r}, TKey::GetClassName() {mem_class!r}")
    sub = f.Get("subdir")
    par_key = sub.GetListOfKeys().FindObject("par")
    check("subdir key's SeekPdir points to the subdir record",
          by_offset[int(par_key.GetSeekKey())].seek_pdir == int(sub.GetSeekDir()),
          f"{by_offset[int(par_key.GetSeekKey())].seek_pdir} vs {sub.GetSeekDir()}")

    # TFile::Map prints from C++ straight to file descriptor 1; run it in a child process to capture it.
    mapper = "import ROOT, sys; ROOT.TFile.Open(sys.argv[1]).Map()"
    map_lines = subprocess.run([sys.executable, "-c", mapper, FNAME], check=True, capture_output=True,
                               text=True).stdout.splitlines()
    print("TFile::Map():")
    for line in map_lines:
        print("   " + line)
    map_entries = []
    for line in map_lines:
        m = re.search(r"At:(\d+)\s+N=(\d+)\s+(\S+)", line)
        if m and m.group(3) != "END":
            map_entries.append((int(m.group(1)), int(m.group(2)), m.group(3)))

    def map_label(k):  # TFile::WalkTKeys relabels three records by offset
        if k.offset == hdr.seek_free:
            return "FreeSegments"
        if k.offset == hdr.seek_info:
            return "StreamerInfo"
        if k.offset == d.seek_keys:
            return "KeysList"
        return k.class_name

    mine = [(k.offset, k.nbytes, map_label(k)) for k in by_offset.values()]
    check("TFile::Map() lists exactly the records found by the raw walk", sorted(mine) == sorted(map_entries),
          f"{len(mine)} records")
    f.Close()
    print(f"\n{FAILS} failure(s)")
    return FAILS


if __name__ == "__main__":
    sys.exit(main())
