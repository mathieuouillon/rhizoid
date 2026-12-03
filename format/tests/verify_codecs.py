#!/usr/bin/env python3
"""Test 10: codecs and checksums of spec §3, §5.5 and §8, implemented in pure Python and checked against ROOT.

  1. XXH64 and XXH3-64 (xxhash_py.py) against the xxhsum CLI, over every input-length code path.
  2. RNTuple checksums in a ROOT-written file: anchor (XXH3 of the 64 field bytes, stored big-endian), and the
     header, footer and page-list envelopes (XXH3 of the uncompressed envelope, stored little-endian).
  3. Class checksums (rootchecksum.py) recomputed from TStreamerInfo alone for every class in the catalogue and
     member-wise files, with the documented exceptions (unique_ptr spelling, pair<>, version-0 classes).
  4. Reading: ROOT writes the same objects with ZLIB, LZMA, legacy (CS), LZ4 and ZSTD; the reference reader
     decompresses every compressed record (LZ4 checksum verified) and gets identical object bytes.
  5. Writing: the reference writer compresses with ZLIB, LZMA, LZ4 and ZSTD; ROOT reads every file cleanly.

    python3 format/tests/verify_codecs.py
"""

import itertools
import os
import random
import struct
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
BUILD = os.path.join(HERE, "build")
sys.path.insert(0, HERE)

import rootfile_layout as rl  # noqa: E402
import rootspec_reference as ref  # noqa: E402
import rootobject as ro  # noqa: E402
import rootchecksum as rc  # noqa: E402
import xxhash_py as xx  # noqa: E402

FAILS = 0


def check(label, ok, detail=""):
    global FAILS
    FAILS += 0 if ok else 1
    print(f"[{'PASS' if ok else 'FAIL'}] {label}" + (f"  ({detail})" if detail else ""))


def ensure(path, cmd):
    if not os.path.exists(path):
        subprocess.run(cmd, check=True, capture_output=True, cwd=HERE)


def infos_of(path):
    d = open(path, "rb").read()
    h = rl.parse_file_header(d)
    sk, sb = ref.read_key_buffer(d, h.seek_info)
    si, _ = ro.read_key_object(ro.Codec(), sb, sk.keylen, "TList")
    return ro.streamer_infos(si)


def section_hashes():
    print("== 1. XXH64 / XXH3-64 against xxhsum")
    random.seed(7)
    lengths = list(range(0, 260, 1)) + [300, 512, 1023, 1024, 1025, 4096, 70000]
    bad = []
    for n in lengths:
        data = bytes(random.getrandbits(8) for _ in range(n))
        for flag, fn in (("-H3", xx.xxh3_64), ("-H1", xx.xxh64)):
            out = subprocess.run(["xxhsum", flag, "-"], input=data, capture_output=True).stdout.decode().split()[0]
            if fn(data) != int(out.split("_")[-1], 16):
                bad.append((flag, n))
    check("XXH3-64 and XXH64 equal xxhsum for every tested length (all code paths: 0-16, 17-128, 129-240, long)",
          not bad, f"{len(lengths)} lengths x 2 algorithms; mismatches {bad[:5]}")


def section_rntuple_checksums():
    print("\n== 2. RNTuple checksums (XXH3-64) in a ROOT-written file")
    path = os.path.join(BUILD, "codec_rntuple.root")
    writer = r"""
import ROOT, sys
ROOT.gInterpreter.Declare('''
#include <ROOT/RNTupleModel.hxx>
#include <ROOT/RNTupleWriter.hxx>
void wr(const char *f){ auto m = ROOT::RNTupleModel::Create(); auto x = m->MakeField<float>("x");
  auto v = m->MakeField<std::vector<int>>("v"); auto w = ROOT::RNTupleWriter::Recreate(std::move(m), "nt", f);
  for (int i = 0; i < 5000; ++i) { *x = i * 0.5f; v->assign(i % 7, i); w->Fill(); } }''')
ROOT.wr(sys.argv[1])
"""
    subprocess.run([sys.executable, "-c", writer, path], check=True, capture_output=True)
    d = open(path, "rb").read()
    h = rl.parse_file_header(d)
    anchor = next(r.key for r in rl.walk_records(d, h) if r.key and r.key.class_name == "ROOT::RNTuple")
    p = d[anchor.offset + anchor.keylen:anchor.offset + anchor.nbytes]
    fields = p[6:70]
    check("anchor checksum = XXH3-64 of the 64 serialized field bytes (after [count][version]), big-endian",
          struct.unpack(">Q", p[70:78])[0] == xx.xxh3_64(fields), hex(xx.xxh3_64(fields)))
    _, _, _, _, seek_h, nb_h, len_h, seek_f, nb_f, len_f, _ = struct.unpack(">4H7Q", fields)

    def envelope(seek, nbytes, length):
        raw = d[seek:seek + nbytes]
        return raw if nbytes == length else ref.unzip_payload(raw, length)

    def env_ok(env):
        return struct.unpack("<Q", env[-8:])[0] == xx.xxh3_64(env[:-8])

    header, footer = envelope(seek_h, nb_h, len_h), envelope(seek_f, nb_f, len_f)
    check("header envelope checksum = XXH3-64 of the uncompressed envelope bytes before it, little-endian",
          env_ok(header), f"{len(header)} bytes")
    check("footer envelope checksum", env_ok(footer), f"{len(footer)} bytes")
    # footer: type/length word, feature flags, header checksum, schema-extension record frame, cluster groups
    pos = 8
    while True:  # feature flags: continue while negative
        flags = struct.unpack_from("<q", footer, pos)[0]
        pos += 8
        if flags >= 0:
            break
    check("footer carries the header envelope's checksum", struct.unpack_from("<Q", footer, pos)[0] ==
          struct.unpack("<Q", header[-8:])[0])
    pos += 8
    pos += abs(struct.unpack_from("<q", footer, pos)[0])  # schema extension record frame
    gsize, ngroups = struct.unpack_from("<qI", footer, pos)
    pos += 12
    rsize = struct.unpack_from("<q", footer, pos)[0]
    rec = pos
    pos += 8 + 8 + 8 + 4  # frame size, min entry, entry span, n clusters
    plen, lsize, loff = struct.unpack_from("<QiQ", footer, pos)
    pagelist = envelope(loff, lsize, plen)
    check("page-list envelope checksum", env_ok(pagelist) and ngroups >= 1, f"{len(pagelist)} bytes, {ngroups} group(s)")


def section_class_checksums():
    print("\n== 3. Class checksums recomputed from TStreamerInfo alone (spec §5.5)")
    ensure(os.path.join(BUILD, "catalog.root"), ["root", "-l", "-b", "-q",
           f'catalog_writer.C("build/catalog.root","build/catalog.jsonl")'])
    ensure(os.path.join(BUILD, "memberwise.root"), ["root", "-l", "-b", "-q",
           'memberwise_writer.C+("build/memberwise.root")'])
    plain, via_unique_ptr, unexplained = [], [], []
    for f in ("catalog.root", "memberwise.root"):
        for info in infos_of(os.path.join(BUILD, f)):
            target = info["fCheckSum"]
            if rc.class_checksum(info, rc.rootobject_element_fields) == target:
                plain.append(info["fName"])
            elif rc.checksum_with_unique_ptr(info, rc.rootobject_element_fields) == target:
                via_unique_ptr.append(info["fName"])
            else:
                unexplained.append((info["fName"], info["fClassVersion"]))
    print(f"   plain: {len(plain)}; std::unique_ptr members respelled: {via_unique_ptr}; unexplained: {unexplained}")
    expected_unexplained = all(n.startswith("pair<") or v == 0 for n, v in unexplained)
    check("every class checksum is reproduced, except pair<> and version-0 (non-persistent) classes",
          expected_unexplained and len(plain) > 100, f"{len(plain) + len(via_unique_ptr)} reproduced")
    check("std::unique_ptr<T> members are hashed as 'unique_ptr<T,default_delete<T> >' although the TStreamerInfo "
          "says 'T*'", set(via_unique_ptr) >= {"TF1", "RooAbsReal"}, ", ".join(via_unique_ptr))


WRITER = r"""
import ROOT, sys, array
f = ROOT.TFile.Open(sys.argv[1], "RECREATE", "", int(sys.argv[2]))
h = ROOT.TH1F("h", "a histogram", 200, -5, 5)
r = ROOT.TRandom3(3)
for _ in range(20000): h.Fill(r.Gaus())
h.Write()
t = ROOT.TTree("t", "t"); x = array.array("f", [0.]); t.Branch("x", x, "x/F")
for i in range(30000): x[0] = r.Gaus(); t.Fill()
t.Write()
ROOT.TObjString("repetitive " * 200).Write("str")
f.Close()
"""


def section_read():
    print("\n== 4. Reading ROOT files written with every algorithm")
    magic_for = {101: b"ZL\x08", 207: b"XZ\x00", 301: b"CS\x08", 404: b"L4", 505: b"ZS\x01"}
    payloads = {}
    for setting, magic in magic_for.items():
        path = os.path.join(BUILD, f"codec_{setting}.root")
        subprocess.run([sys.executable, "-c", WRITER, path, str(setting)], check=True, capture_output=True)
        d = open(path, "rb").read()
        h = rl.parse_file_header(d)
        seen, ok, n = set(), True, 0
        for r in rl.walk_records(d, h):
            k = r.key
            if not k or not k.compressed:
                continue
            raw = d[k.offset + k.keylen:k.offset + k.nbytes]
            seen.add(raw[:3] if magic != b"L4" else raw[:2])
            try:
                data = ref.unzip_payload(raw, k.objlen)
                ok = ok and len(data) == k.objlen
                n += 1
                if k.name == "h" and k.class_name == "TH1F":
                    payloads[setting] = data
            except Exception as e:  # noqa: BLE001
                ok = False
                print(f"   {setting}: {k.class_name} {k.name}: {e}")
        lz4ver = ""
        if magic == b"L4":
            first = next(r.key for r in rl.walk_records(d, h) if r.key and r.key.compressed)
            lz4ver = f", L4 third byte (LZ4 major version) = {d[first.offset + first.keylen + 2]}"
        check(f"setting {setting}: every compressed record decodes to ObjLen with magic {magic!r}",
              ok and seen == {magic} and n > 0 and h.compress == setting,
              f"{n} records, header fCompress {h.compress}, magics {sorted(seen)}{lz4ver}")
    ref_bytes = payloads.get(101)
    check("the TH1F decompresses to identical bytes under all five algorithms",
          ref_bytes is not None and all(v == ref_bytes for v in payloads.values()), f"{len(payloads)} files")


READBACK = r"""
import ROOT, sys
f = ROOT.TFile.Open(sys.argv[1])
s = f.Get("str"); n = f.Get("named")
print("RESULT", int(f.IsZombie()), int(f.TestBit(ROOT.TFile.kRecovered)), s.GetString().Data() == sys.argv[2],
      n.GetTitle() == sys.argv[3], flush=True)
"""


def section_write():
    print("\n== 5. Writing with every algorithm; ROOT reads the files")
    text, title = "written by the reference writer " * 40, "title " * 60
    for setting in (101, 109, 207, 404, 505):
        path = os.path.join(BUILD, f"codec_written_{setting}.root")
        objs = [("TObjString", "str", "", ref.tobjstring_payload(text)),
                ("TNamed", "named", "", ref.tnamed_payload("named", title))]
        ref.write_minimal_file(path, objs, compress_level=setting)
        d = open(path, "rb").read()
        magics = {d[k.offset + k.keylen:k.offset + k.keylen + 2] for k in
                  (r.key for r in rl.walk_records(d, rl.parse_file_header(d))) if k and k.compressed}
        r = subprocess.run([sys.executable, "-c", READBACK, path, text, title], capture_output=True, text=True)
        res = [l for l in r.stdout.splitlines() if l.startswith("RESULT")]
        noise = [l for l in (r.stdout + r.stderr).splitlines() if l.startswith(("Error", "Warning"))]
        check(f"setting {setting}: ROOT reads both objects from the reference-written file",
              res == ["RESULT 0 0 True True"] and not noise and len(magics) == 1,
              f"{len(d)} bytes, magics {sorted(magics)}; {res} {noise[:2]}")


def main():
    os.makedirs(BUILD, exist_ok=True)
    section_hashes()
    section_rntuple_checksums()
    section_class_checksums()
    section_read()
    section_write()
    print(f"\n{FAILS} failure(s)")
    return FAILS


if __name__ == "__main__":
    sys.exit(main())
