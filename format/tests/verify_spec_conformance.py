#!/usr/bin/env python3
"""Test 6: the language-agnostic spec (docs/root-file-format-spec.md) against real ROOT, both directions.

  A. Read: ROOT writes a file; rootspec_reference.py (no ROOT, stdlib only) decodes the keys list, free
     segments, the StreamerInfo record, TObjString / TNamed / TParameter<double> / TList with a shared object,
     and TTree baskets (flat and std::vector<float> branches). Every value is compared with what ROOT reports.
  B. Write: rootspec_reference.write_minimal_file builds a file from scratch (header, TFile key, directory,
     keys list, StreamerInfo, free segments); ROOT must open it without recovery and read the objects.

    python3 format/tests/verify_spec_conformance.py
"""

import json
import os
import struct
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
BUILD = os.path.join(HERE, "build")
sys.path.insert(0, HERE)

import rootfile_layout as rl  # noqa: E402
import rootspec_reference as ref  # noqa: E402

FAILS = 0


def check(label, ok, detail=""):
    global FAILS
    FAILS += 0 if ok else 1
    print(f"[{'PASS' if ok else 'FAIL'}] {label}" + (f"  ({detail})" if detail else ""))


WRITER = r"""
import ROOT, sys, array
f = ROOT.TFile.Open(sys.argv[1], "RECREATE")
ROOT.TObjString("hello spec").Write("str")
ROOT.TNamed("named", "a title").Write()
p = ROOT.TParameter("double")("par", 3.25); p.Write()
a = ROOT.TObjString("shared"); b = ROOT.TObjString("other")
l = ROOT.TList(); l.Add(a, "opt1"); l.Add(a); l.Add(b)
f.WriteObject(l, "list")
t = ROOT.TTree("t", "spec tree")
x = array.array("f", [0.]); n = array.array("i", [0]); v = ROOT.std.vector("float")()
t.Branch("x", x, "x/F"); t.Branch("n", n, "n/I"); t.Branch("v", v)
for i in range(50):
    x[0] = i * 0.5; n[0] = i
    v.clear()
    for k in range(i % 4):
        v.push_back(i + k / 10.)
    t.Fill()
t.Write()
f.Close()
"""

ROOT_SIDE = r"""
import ROOT, sys, json
f = ROOT.TFile.Open(sys.argv[1])
out = {"keys": [[k.GetName(), k.GetClassName(), k.GetCycle(), int(k.GetSeekKey())] for k in f.GetListOfKeys()]}
infos = f.GetStreamerInfoList()
out["infos"] = {}
for si in infos:
    if si.IsA().GetName() != "TStreamerInfo":
        out.setdefault("other_records", []).append([si.GetName(), si.IsA().GetName()])
        continue
    out["infos"][si.GetName()] = {"checksum": int(si.GetCheckSum()), "version": int(si.GetClassVersion()),
        "elements": [[e.GetName(), int(e.GetType()), str(e.GetTypeName()), e.IsA().GetName()] for e in si.GetElements()]}
print("JSON" + json.dumps(out))
"""

READBACK = r"""
import ROOT, sys
f = ROOT.TFile.Open(sys.argv[1])
s = f.Get("str"); nm = f.Get("named")
print("RESULT", int(f.IsZombie()), int(f.TestBit(ROOT.TFile.kRecovered)), "|".join(k.GetName() for k in f.GetListOfKeys()),
      s.GetString().Data() if s else "None", nm.GetTitle() if nm else "None", sep="\t", flush=True)
"""


def part_a():
    print("== A. Reading a ROOT-written file with the reference reader (no ROOT in this process)")
    path = os.path.join(BUILD, "spec_read.root")
    subprocess.run([sys.executable, "-c", WRITER, path], check=True)
    root_view = None
    r = subprocess.run([sys.executable, "-c", ROOT_SIDE, path], capture_output=True, text=True, check=True)
    for line in r.stdout.splitlines():
        if line.startswith("JSON"):
            root_view = json.loads(line[4:])
    data = open(path, "rb").read()
    hdr = rl.parse_file_header(data)
    dirrec = rl.parse_directory_record(data, hdr.begin + hdr.nbytes_name)

    # A1 keys list
    _, keys = ref.read_keys_list(data, dirrec.seek_keys)
    mine = [[k.name, k.class_name, k.cycle, k.seek_key] for k in keys]
    check("A1 keys list record (Int nkeys + key headers) == TFile::GetListOfKeys()", mine == root_view["keys"],
          f"{len(mine)} keys: " + ", ".join(f"{k[0]};{k[2]}" for k in mine))

    # A2 free segments
    segs = ref.read_free_segments(data, hdr.seek_free)
    print(f"   free segments (version, first, last): {segs}")
    check("A2 last free segment is [fEND, 2000000000] (TFile starts with one TFree up to kStartBigFile)",
          segs[-1][1] == hdr.end and segs[-1][2] == ref.K_START_BIG_FILE, str(segs[-1]))

    # A3 StreamerInfo record
    key, buf = ref.read_key_buffer(data, hdr.seek_info)
    b = ref.Buffer(buf, key.keylen)
    readers = ref.bootstrap_readers()
    lst = readers["TList"](b)
    check("A3 StreamerInfo record decodes as one TList and consumes the whole buffer", b.pos == len(buf),
          f"{b.pos} of {len(buf)} bytes, {len(lst['items'])} records")
    infos = [o for o, _ in lst["items"] if o["_class"] == "TStreamerInfo"]
    others = [o for o, _ in lst["items"] if o["_class"] != "TStreamerInfo"]
    same = True
    for si in infos:
        rv = root_view["infos"].get(si["name"])
        mine_el = [[e["name"], e["fType"], e["fTypeName"], e["_class"]] for e in si["elements"]]
        if not rv or rv["checksum"] != si["fCheckSum"] or rv["version"] != si["fClassVersion"] or \
                rv["elements"] != mine_el:
            same = False
            print(f"   mismatch for {si['name']}: mine={mine_el} root={rv}")
    check("A3 every TStreamerInfo (name, checksum, class version, elements) matches ROOT",
          same and len(infos) == len(root_view["infos"]), f"{len(infos)} classes")
    check("A3 the record also holds the 'listOfRules' TList (I/O rules)",
          any(o.get("fName") == "listOfRules" for o in others), str([(o["_class"], o.get("fName")) for o in others]))
    for name in ("TObjString", "TParameter<double>", "TBranchElement"):
        si = next(i for i in infos if i["name"] == name)
        print(f"   {name} v{si['fClassVersion']} checksum=0x{si['fCheckSum']:08x}: " +
              ", ".join(f"{e['_class'][9:]}:{e['name']}({e['fType']},{e['fTypeName']})" for e in si["elements"]))

    # A4 objects
    def obj_at(name):
        k = next(k for k in keys if k.name == name)
        kh, kb = ref.read_key_buffer(data, k.seek_key)
        return ref.Buffer(kb, kh.keylen)

    s = ref.read_tobjstring(obj_at("str"))
    check("A4 TObjString = [count|0x40000000][v1][TObject: v1, fUniqueID, fBits][TString]",
          s["fString"] == "hello spec" and s["version"] == 1 and s["TObject"]["version"] == 1, s["fString"])
    nm = ref.read_tnamed(obj_at("named"))
    check("A4 TNamed = [count][v1][TObject][TString name][TString title]",
          (nm["fName"], nm["fTitle"]) == ("named", "a title"))
    dec = ref.StreamerInfoDecoder(infos)
    par = dec.read(obj_at("par"), "TParameter<double>")
    check("A4 TParameter<double> decoded generically from its own TStreamerInfo", par.get("fVal") == 3.25 and
          par.get("fName") == "par", json.dumps({k: v for k, v in par.items() if not isinstance(v, dict)}))
    lb = obj_at("list")
    lst = readers["TList"](lb)
    items = lst["items"]
    check("A4 TList: 3 items, options ['opt1','',''] and item 2 is a back-reference to item 1",
          len(items) == 3 and items[0][0] is items[1][0] and [o for _, o in items] == ["opt1", "", ""] and
          items[2][0]["fString"] == "other", f"same object: {items[0][0] is items[1][0]}")

    # A5 baskets
    baskets = {r.key.name: r.key for r in rl.walk_records(data, hdr) if r.key and r.key.class_name == "TBasket"}
    _, hx, dx, ox = ref.read_basket(data, baskets["x"].offset)
    vals = list(struct.unpack_from(f">{hx['fNevBuf']}f", dx, baskets["x"].keylen))
    check("A5 flat x/F basket: no entry offsets (buffer ends at fLast), 4-byte big-endian floats from KeyLen",
          ox is None and hx["fLast"] == baskets["x"].keylen + 4 * 50 and vals == [i * 0.5 for i in range(50)],
          f"flag={hx['flag']} fNevBuf={hx['fNevBuf']} fNevBufSize={hx['fNevBufSize']} fLast={hx['fLast']}")
    kv, hv, dv, ov = ref.read_basket(data, baskets["v"].offset)
    print(f"   v basket header {hv}, {len(ov)} offsets, first five {ov[:5]}")
    check("A5 the on-disk basket flag byte is 0 for both baskets (header written header-only by WriteBuffer)",
          hx["flag"] == 0 and hv["flag"] == 0, f"x {hx['flag']}, v {hv['flag']}")
    check("A5 variable-size branch: fNevBufSize holds fEntryOffsetLen (1000), offsets array has fNevBuf+1 ints",
          hv["fNevBufSize"] == 1000 and len(ov) == hv["fNevBuf"] + 1, f"{len(ov)} offsets")
    ok = True
    decoded = []
    for i in range(hv["fNevBuf"]):
        start = ov[i]
        stop = ov[i + 1] if i + 1 < hv["fNevBuf"] else hv["fLast"]
        eb = ref.Buffer(dv, start)
        ver, end = eb.version()
        versions = locals().setdefault("versions", set()); versions.add(ver)
        cnt = eb.i32()
        floats = list(struct.unpack_from(f">{cnt}f", dv, eb.pos))
        eb.pos += 4 * cnt
        exp = [struct.unpack(">f", struct.pack(">f", i + k / 10.))[0] for k in range(i % 4)]
        decoded.append(floats)
        ok = ok and eb.pos == stop and end == stop and floats == exp
    check("A5 std::vector<float> basket: entry i = [count|0x40000000][version][Int n][n floats] at offsets[i]",
          ok and hv["fNevBuf"] == 50, f"entries 0..4 = {decoded[:5]}; version field(s) {sorted(versions)}")
    check("A5 entry offsets are absolute positions in (key header + payload): offsets[0] == KeyLen",
          ov[0] == kv.keylen, f"offsets[0]={ov[0]}, KeyLen={kv.keylen}")


def part_b():
    print("\n== B. Writing a file from scratch with the reference writer, then reading it with ROOT")
    for level in (0, 1):
        path = os.path.join(BUILD, f"spec_written_zlib{level}.root")
        objs = [("TObjString", "str", "", ref.tobjstring_payload("written without ROOT " * 3)),
                ("TNamed", "named", "", ref.tnamed_payload("named", "title from the reference writer"))]
        info = ref.write_minimal_file(path, objs, compress_level=level)
        r = subprocess.run([sys.executable, "-c", READBACK, path], capture_output=True, text=True)
        res = [l.split("\t") for l in r.stdout.splitlines() if l.startswith("RESULT")]
        noise = [l for l in (r.stdout + r.stderr).splitlines() if l.startswith(("Error", "Warning"))]
        ok = bool(res) and res[0][1:] == ["0", "0", "str|named", "written without ROOT " * 3,
                                          "title from the reference writer"]
        check(f"B ROOT opens the reference-written file (compression {100 + level if level else 0}) cleanly and "
              f"reads both objects", ok and not noise,
              f"{os.path.getsize(path)} bytes, ROOT says {res[0][1:] if res else r.stderr[-300:]}"
              + (f"; messages: {noise}" if noise else ""))
        data = open(path, "rb").read()
        hdr = rl.parse_file_header(data)
        check(f"B reference reader re-reads its own file (compression {level})",
              hdr.end == info["end"] == len(data) and
              ref.read_tobjstring(ref.Buffer(*_kb(data, "str")))["fString"] == "written without ROOT " * 3)


def _kb(data, name):
    hdr = rl.parse_file_header(data)
    d = rl.parse_directory_record(data, hdr.begin + hdr.nbytes_name)
    _, keys = ref.read_keys_list(data, d.seek_keys)
    k = next(k for k in keys if k.name == name)
    kh, buf = ref.read_key_buffer(data, k.seek_key)
    return buf, kh.keylen


def main():
    os.makedirs(BUILD, exist_ok=True)
    part_a()
    part_b()
    print(f"\n{FAILS} failure(s)")
    return FAILS


if __name__ == "__main__":
    sys.exit(main())
