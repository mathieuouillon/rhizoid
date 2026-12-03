#!/usr/bin/env python3
"""Test 5: key cycles, kOverwrite, Purge, recovery of an unclosed file, and hadd / TFileMerger behaviour.

    python3 format/tests/verify_merge_and_recovery.py

Outputs go to format/tests/build/. Exit status is the number of failed checks.
"""

import os
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
BUILD = os.path.join(HERE, "build")
sys.path.insert(0, HERE)

import rootfile_layout as rl  # noqa: E402
import ROOT  # noqa: E402

ROOT.gROOT.SetBatch(True)
FAILS = 0


def check(label, ok, detail=""):
    global FAILS
    FAILS += 0 if ok else 1
    print(f"[{'PASS' if ok else 'FAIL'}] {label}" + (f"  ({detail})" if detail else ""))


def p(name):
    return os.path.join(BUILD, name)


def raw_records(path):
    with open(path, "rb") as fh:
        buf = fh.read()
    return rl.walk_records(buf, rl.parse_file_header(buf))


def section_cycles():
    print("== 1. Cycles, kOverwrite and Purge")
    path = p("cycles.root")
    f = ROOT.TFile.Open(path, "RECREATE")
    h = ROOT.TH1F("h", "h", 10, 0, 1)
    for i in range(3):
        h.Fill(0.5)
        h.Write()  # each Write adds a key with cycle+1
    cycles = sorted(k.GetCycle() for k in f.GetListOfKeys() if k.GetName() == "h")
    check("three Write() calls give cycles 1, 2, 3", cycles == [1, 2, 3], str(cycles))
    check("Get('h') returns the highest cycle (3 entries)", f.Get("h").GetEntries() == 3)
    check("Get('h;1') returns cycle 1 (1 entry)", f.Get("h;1").GetEntries() == 1)
    g = ROOT.TH1F("g", "g", 10, 0, 1)
    g.Write()
    g.Fill(0.1)
    g.Write("", ROOT.TObject.kOverwrite)
    gc = [k.GetCycle() for k in f.GetListOfKeys() if k.GetName() == "g"]
    check("Write(kOverwrite) keeps a single key for 'g'", len(gc) == 1, f"cycles {gc}")
    f.Purge()  # keep only the highest cycle of each name
    left = sorted((k.GetName(), k.GetCycle()) for k in f.GetListOfKeys())
    check("Purge() keeps only the highest cycle", left == [("g", gc[0]), ("h", 3)], str(left))
    f.Close()
    gaps = [r for r in raw_records(path) if r.gap]
    check("deleted keys become GAP records (negative Nbytes) in the raw file", len(gaps) >= 1,
          f"{len(gaps)} gap(s): {[r.nbytes for r in gaps]}")


CRASHER = r"""
import ROOT, os, sys, array
f = ROOT.TFile.Open(sys.argv[1], "RECREATE")
t = ROOT.TTree("t", "unclosed")
x = array.array("d", [0.])
t.Branch("x", x, "x/D")
t.SetAutoSave(0)
for i in range(20000):
    x[0] = i
    t.Fill()
    if i == 9999:
        t.AutoSave(sys.argv[2])  # "" or "SaveSelf": tree header written for the first 10000 entries
f.Flush()
os._exit(0)                      # no TFile::Close()
"""

OPENER = r"""
import ROOT, sys
if sys.argv[2] == "norecover":
    ROOT.gEnv.SetValue("TFile.Recover", 0)
f = ROOT.TFile.Open(sys.argv[1])
t = f.Get("t") if f and not f.IsZombie() else None
print("RESULT", int(f.IsZombie()) if f else 1, int(f.TestBit(ROOT.TFile.kRecovered)) if f else 0,
      t.GetEntries() if t else -1, flush=True)
"""


def open_unclosed(path, mode="default"):
    r = subprocess.run([sys.executable, "-c", OPENER, path, mode], capture_output=True, text=True)
    out = r.stdout + r.stderr
    for line in out.splitlines():
        if line.startswith(("Warning", "Info", "Error", "RESULT")):
            print("   " + line)
    res = [l for l in out.splitlines() if l.startswith("RESULT")]
    vals = tuple(int(v) for v in res[0].split()[1:]) if res else (1, 0, -1)
    return vals, out


def section_recovery():
    print("\n== 2. Unclosed files and TFile::Recover")
    a = p("unclosed_saveself.root")
    subprocess.run([sys.executable, "-c", CRASHER, a, "SaveSelf"], check=True)
    with open(a, "rb") as fh:
        hdr = rl.parse_file_header(fh.read(100))
    print(f"   AutoSave('SaveSelf') then crash: size {os.path.getsize(a)}, header fEND={hdr.end}")
    (zombie, recovered, entries), out = open_unclosed(a)
    check("AutoSave('SaveSelf') rewrote keys list + header: file opens with no recovery, 10000 entries",
          zombie == 0 and recovered == 0 and entries == 10000 and "trying to recover" not in out,
          f"zombie={zombie} recovered={recovered} entries={entries}")

    b = p("unclosed_plain.root")
    subprocess.run([sys.executable, "-c", CRASHER, b, ""], check=True)
    with open(b, "rb") as fh:
        hdr = rl.parse_file_header(fh.read(100))
    print(f"   AutoSave() then crash: size {os.path.getsize(b)}, header fEND={hdr.end}, fSeekFree={hdr.seek_free}")
    (zombie, recovered, entries), out = open_unclosed(b)
    check("ROOT warns that the file was not closed and tries to recover", "trying to recover" in out)
    check("recovered file is not a zombie and has TFile::kRecovered set", zombie == 0 and recovered == 1,
          f"zombie={zombie} recovered={recovered}")
    check("the TTree is recovered at its last AutoSave (10000 of 20000 entries)", entries == 10000, str(entries))
    (zombie, recovered, entries), out = open_unclosed(b, "norecover")
    check("with TFile.Recover = 0 the same file opens as a zombie", zombie == 1, f"zombie={zombie}")


WRITER = r"""
import ROOT, sys, array
f = ROOT.TFile.Open(sys.argv[1], "RECREATE", "", int(sys.argv[2]))
t = ROOT.TTree("t", "t")
x = array.array("f", [0.])
t.Branch("x", x, "x/F")
r = ROOT.TRandom3(int(sys.argv[3]))
for i in range(50000):
    x[0] = r.Gaus()
    t.Fill()
t.Write()
h = ROOT.TH1F("h1", "h1", 10, -3, 3); h.FillRandom("gaus", 100); h.Write()
h2 = ROOT.TH1F("h2", "h2", 10, -3, 3); h2.FillRandom("gaus", 100); h2.Write()
f.Close()
"""


def zip_bytes(path):
    f = ROOT.TFile.Open(path)
    b = f.Get("t").GetBranch("x")
    out = (int(b.GetZipBytes()), int(b.GetCompressionSettings()), int(f.Get("t").GetEntries()))
    f.Close()
    return out


def section_merge():
    print("\n== 3. hadd and TFileMerger")
    a, b = p("merge_a.root"), p("merge_b.root")
    subprocess.run([sys.executable, "-c", WRITER, a, "101", "1"], check=True)
    subprocess.run([sys.executable, "-c", WRITER, b, "101", "2"], check=True)
    za, zb = zip_bytes(a), zip_bytes(b)

    def hadd(out, *flags):
        r = subprocess.run(["hadd", *flags, out, a, b], capture_output=True, text=True)
        return r.returncode

    out_fast = p("merged_default.root")
    check("hadd (no compression flag) succeeds", hadd(out_fast, "-f") == 0)
    zf = zip_bytes(out_fast)
    check("default hadd output: 101, 100000 entries", zf[1] == 101 and zf[2] == 100000, str(zf))
    check("same compression in and out: baskets fast-copied (zipped bytes == sum of inputs)",
          zf[0] == za[0] + zb[0], f"{zf[0]} vs {za[0] + zb[0]}")
    out_zstd = p("merged_f505.root")
    check("hadd -f505 succeeds", hadd(out_zstd, "-f505") == 0)
    zz = zip_bytes(out_zstd)
    check("hadd -f505: baskets recompressed to 505 (sizes differ from the inputs)",
          zz[1] == 505 and zz[0] != za[0] + zb[0], str(zz))
    fm = ROOT.TFile.Open(out_fast)  # keep the file alive while its histogram is used
    h = fm.Get("h1")
    check("histograms are added (h1 entries 200)", h.GetEntries() == 200, str(h.GetEntries()))
    fm.Close()

    m = ROOT.TFileMerger(False)
    m.OutputFile(p("merged_onlylisted.root"), "RECREATE")
    m.AddFile(a)
    m.AddFile(b)
    m.AddObjectNames("h1")
    ok = m.PartialMerge(ROOT.TFileMerger.kAll | ROOT.TFileMerger.kRegular | ROOT.TFileMerger.kOnlyListed)
    fo = ROOT.TFile.Open(p("merged_onlylisted.root"))
    names = sorted(k.GetName() for k in fo.GetListOfKeys())
    fo.Close()
    check("TFileMerger kOnlyListed with AddObjectNames('h1') writes only h1", bool(ok) and names == ["h1"],
          str(names))

    if ROOT.gROOT.GetVersionInt() >= 63600:
        ROOT.gInterpreter.Declare(r"""
        #include <ROOT/RNTupleModel.hxx>
        #include <ROOT/RNTupleWriter.hxx>
        #include <ROOT/RNTupleWriteOptions.hxx>
        #include <ROOT/RNTupleInspector.hxx>
        namespace mrg {
        inline void write(const char *fn, int comp, int seed) {
           auto model = ROOT::RNTupleModel::Create();
           auto x = model->MakeField<float>("x");
           ROOT::RNTupleWriteOptions o; o.SetCompression(comp);
           auto w = ROOT::RNTupleWriter::Recreate(std::move(model), "nt", fn, o);
           for (int i = 0; i < 1000; ++i) { *x = i + seed; w->Fill(); }
        }
        inline long long info(const char *fn, bool entries) {
           auto insp = ROOT::Experimental::RNTupleInspector::Create("nt", fn);
           if (entries) return (long long)insp->GetDescriptor().GetNEntries();
           auto cs = insp->GetCompressionSettings(); return cs ? (long long)*cs : -1;
        }
        }""")
        na, nb = p("nt_a.root"), p("nt_b.root")
        ROOT.mrg.write(na, 207, 0)
        ROOT.mrg.write(nb, 207, 1000)
        outn = p("nt_merged_default.root")
        r = subprocess.run(["hadd", "-f", outn, na, nb], capture_output=True, text=True)
        comp, ent = ROOT.mrg.info(outn, False), ROOT.mrg.info(outn, True)
        check("hadd on RNTuple inputs written with 207: output uses the RNTuple default 505 (DefaultCompression, 6.36+)",
              r.returncode == 0 and comp == 505 and ent == 2000, f"compression {comp}, entries {ent}")
        outk = p("nt_merged_ff.root")
        r = subprocess.run(["hadd", "-ff", outk, na, nb], capture_output=True, text=True)
        comp2 = ROOT.mrg.info(outk, False)
        check("hadd -ff on RNTuple inputs keeps the first source's 207 (FirstSrcCompression)",
              r.returncode == 0 and comp2 == 207, f"compression {comp2}")


def main():
    os.makedirs(BUILD, exist_ok=True)
    section_cycles()
    section_recovery()
    section_merge()
    print(f"\n{FAILS} failure(s)")
    return FAILS


if __name__ == "__main__":
    sys.exit(main())
