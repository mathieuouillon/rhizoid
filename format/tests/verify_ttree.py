#!/usr/bin/env python3
"""Test 12: TTree reading and writing without ROOT (spec §7), prototyped in roottree.py on the general codec.

  A. Reading: tree_writer.C (ACLiC) writes three trees: leaf lists (/I, [n]/F, /D, /C, /O), vector<float>,
     std::string, a split object (base + Double32_t + vector + string members), the same object unsplit, a split
     vector<Track>, a split TClonesArray; one memory-resident tree whose baskets are embedded in the TTree object;
     one with several baskets per branch. Every entry decoded without ROOT must equal ROOT's own dump.
  B. Writing: a TTree built from schemas (TreeWriter + FileBuilder: /I, [n]/F, /D, /C, /O, vector<float>) is read
     by ROOT (values, GetEntries, no warnings) and by the reader.

    python3 format/tests/verify_ttree.py
"""

import os
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
BUILD = os.path.join(HERE, "build")
sys.path.insert(0, HERE)

import rootfile_layout as rl  # noqa: E402
import rootspec_reference as ref  # noqa: E402
import rootobject as ro  # noqa: E402
import roottree as rt  # noqa: E402
from verify_generic_codec import all_keys  # noqa: E402

FAILS = 0
LIB = os.path.join(HERE, "tree_writer_C.so")


def check(label, ok, detail=""):
    global FAILS
    FAILS += 0 if ok else 1
    print(f"[{'PASS' if ok else 'FAIL'}] {label}" + (f"  ({detail})" if detail else ""))


def q(x):  # Double32_t //[0,10,8]
    return x[1] * 10 / 256 if x[0] == "u" else x[1]


def items(x):
    return x.items if isinstance(x, ro.Stl) else x


def codec_dump(R, nentries):
    cols = {n: R.values(n) for n in ("n", "arr", "d", "cstr", "flag", "vf", "sstr", "charge", "id", "pt", "q",
                                     "samples", "label", "unsplit", "tracks.id", "tracks.q", "tracks.samples",
                                     "tracks.label", "clones.fString")}
    lines = []
    for e in range(nentries):
        un = cols["unsplit"][e]
        tracks = "".join(f"{i}:{q(qq):g}:{len(s)}:{lab},"
                         for i, qq, s, lab in zip(cols["tracks.id"][e], cols["tracks.q"][e],
                                                  items(cols["tracks.samples"][e]), items(cols["tracks.label"][e])))
        lines.append(
            f"ENTRY {e} n={cols['n'][e]['n']} arr=" + "".join(f"{x:g}," for x in cols["arr"][e]["arr"]) +
            f" d={cols['d'][e]['d']:g} cstr={cols['cstr'][e]['cstr']} flag={cols['flag'][e]['flag']}"
            f" vf={len(items(cols['vf'][e]))} sstr={cols['sstr'][e]}"
            f" one={cols['charge'][e]}/{cols['id'][e]}/{cols['pt'][e]:g}/{q(cols['q'][e]):g}/"
            f"{len(items(cols['samples'][e]))}/{items(cols['label'][e])}"
            f" unsplit={un['id']}/{items(un['label'])} tracks={tracks} clones=" +
            "".join(f"{s}," for s in items(cols["clones.fString"][e])))
    return lines


def main():
    os.makedirs(BUILD, exist_ok=True)
    src = os.path.join(BUILD, "trees.root")
    subprocess.run(["root", "-l", "-b", "-q", f'{os.path.join(HERE, "tree_writer.C")}+("{src}")'],
                   check=True, capture_output=True, cwd=HERE)
    data = open(src, "rb").read()
    hdr, keys = all_keys(data)
    sk, sb = ref.read_key_buffer(data, hdr.seek_info)
    si, _ = ro.read_key_object(ro.Codec(), sb, sk.keylen, "TList")
    codec = ro.Codec(ro.streamer_infos(si))

    print("== A. Reading every entry without ROOT")
    for tname, desc in (("tree", "baskets on disk"), ("memtree", "baskets embedded in the TTree object"),
                        ("manybaskets", "4 baskets per branch")):
        key = max((k for n, k in keys if n == tname), key=lambda k: k.cycle)
        kh, kb = ref.read_key_buffer(data, key.seek_key)
        tree, notes = ro.read_key_object(codec, kb, kh.keylen, "TTree")
        r = subprocess.run(["root", "-l", "-b", "-q", "-e", f'gSystem->Load("{LIB}"); tree_dump("{src}","{tname}");'],
                           capture_output=True, text=True)
        root_lines = [l for l in r.stdout.splitlines() if l.startswith("ENTRY")]
        try:
            mine = codec_dump(rt.TreeReader(data, codec, tree), tree["fEntries"])
            diff = next((f"{a}\n      vs {b}" for a, b in zip(root_lines, mine) if a != b), "")
        except Exception as e:  # noqa: BLE001
            mine, diff = [], f"{type(e).__name__}: {e}"
        check(f"'{tname}' ({desc}): all {tree['fEntries']} entries equal ROOT's dump; TTree object decodes and "
              f"re-encodes byte-identically",
              mine == root_lines and len(mine) == tree["fEntries"] and not notes and
              ro.write_key_object(codec, tree, kh.keylen) == kb[kh.keylen:], diff[:300])
        if tname == "tree":
            print("   " + mine[2][:250])

    print("\n== B. Writing a TTree from schemas")
    path = os.path.join(BUILD, "tree_written.root")
    fb = ref.FileBuilder(path, compress=101)
    n = 12
    values = {"n": [i % 4 for i in range(n)], "arr": [[i + 0.5 * k for k in range(i % 4)] for i in range(n)],
              "d": [1.25 * i for i in range(n)], "cstr": [("s" * (i % 5)) + str(i) for i in range(n)],
              "flag": [i % 2 for i in range(n)], "vf": [[0.5 * i] * (i % 3) for i in range(n)]}
    columns = [{"name": "n", "type": "I"}, {"name": "arr", "type": "F", "count": "n"}, {"name": "d", "type": "D"},
               {"name": "cstr", "type": "C"}, {"name": "flag", "type": "O"}, {"name": "vf", "type": "vector<float>"}]
    codec.reset_written()
    rt.TreeWriter(codec, fb, "written", "a TTree built without ROOT").write(columns, values)
    used = sorted(codec.written)
    codec.written = None
    print(f"   classes serialized through schemas: {used}")
    fb.close(ro.streamer_info_record(codec, used, ref._keylen("TList", "StreamerInfo", "Doubly linked list")))
    dump = ('TFile f("%s"); auto t = f.Get<TTree>("written"); Int_t n; Float_t arr[8]; Double_t d; Char_t cs[64]; '
            'Bool_t fl; std::vector<float> *vf = nullptr; t->SetBranchAddress("n",&n); t->SetBranchAddress("arr",arr); '
            't->SetBranchAddress("d",&d); t->SetBranchAddress("cstr",cs); t->SetBranchAddress("flag",&fl); '
            't->SetBranchAddress("vf",&vf); printf("NENTRIES %%lld\\n", t->GetEntries()); '
            'for (Long64_t e = 0; e < t->GetEntries(); ++e) { t->GetEntry(e); printf("ROW %%d|", n); '
            'for (int k = 0; k < n; ++k) printf("%%g,", arr[k]); printf("|%%g|%%s|%%d|", d, cs, fl); '
            'for (auto x : *vf) printf("%%g,", x); printf("\\n"); }') % path
    r = subprocess.run(["root", "-l", "-b", "-q", "-e", dump], capture_output=True, text=True)
    rows = [l for l in r.stdout.splitlines() if l.startswith("ROW")]
    noise = [l for l in (r.stdout + r.stderr).splitlines() if l.startswith(("Error", "Warning"))]
    expected = [f"ROW {values['n'][i]}|" + "".join(f"{x:g}," for x in values["arr"][i]) +
                f"|{values['d'][i]:g}|{values['cstr'][i]}|{values['flag'][i]}|" +
                "".join(f"{x:g}," for x in values["vf"][i]) for i in range(n)]
    check("ROOT opens the written file without warnings and sees 12 entries",
          f"NENTRIES {n}" in r.stdout and not noise, " ".join(noise)[:300])
    check("ROOT reads every value of every branch as written", rows == expected,
          next((f"{a} vs {b}" for a, b in zip(rows, expected) if a != b), f"{len(rows)} rows")[:200])
    wdata = open(path, "rb").read()
    wh, wkeys = all_keys(wdata)
    wkey = next(k for nm, k in wkeys if nm == "written")
    wkh, wkb = ref.read_key_buffer(wdata, wkey.seek_key)
    wtree, _ = ro.read_key_object(codec, wkb, wkh.keylen, "TTree")
    R = rt.TreeReader(wdata, codec, wtree)
    back = [[R.values("n")[i]["n"], R.values("arr")[i]["arr"], R.values("cstr")[i]["cstr"], items(R.values("vf")[i])]
            for i in range(n)]
    check("the reader reads the written tree back", back == [[values["n"][i], values["arr"][i], values["cstr"][i],
                                                               values["vf"][i]] for i in range(n)])
    print(f"\n{FAILS} failure(s)")
    return FAILS


if __name__ == "__main__":
    sys.exit(main())
