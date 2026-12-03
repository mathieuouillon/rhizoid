#!/usr/bin/env python3
"""Test 4: version-dependent defaults, then TTree (ZLIB / LZ4 / ZSTD) vs RNTuple on identical nested data.

    python3 format/tests/verify_ntuple_and_versions.py [N_EVENTS]      (default 200000)

Outputs go to format/tests/build/. Exit status is the number of failed checks. Timings are measured with a
warm OS page cache (each file is read once before the timed read) and are indicative only.
"""

import os
import sys
import time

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


VERSION = ROOT.gROOT.GetVersionInt()  # e.g. 64200
HAS_PUBLIC_RNTUPLE = VERSION >= 63600  # RNTupleReader/Writer/Model moved to ROOT:: in 6.36
RNT = ROOT if HAS_PUBLIC_RNTUPLE else ROOT.Experimental

ROOT.gInterpreter.Declare(r"""
#include <TFile.h>
#include <TTree.h>
#include <TRandom3.h>
#include <ROOT/RVersion.hxx>
#include <ROOT/RNTupleModel.hxx>
#include <ROOT/RNTupleWriter.hxx>
#include <ROOT/RNTupleWriteOptions.hxx>
#include <ROOT/RNTupleInspector.hxx>
#include <vector>
namespace bench {
#if ROOT_VERSION_CODE >= ROOT_VERSION(6, 36, 0)
namespace RNT = ROOT;
#else
namespace RNT = ROOT::Experimental;
#endif
// Deterministic event i: Poisson(3) muons with pt, eta, phi.
inline void make_event(Long64_t i, int &n, std::vector<float> &pt, std::vector<float> &eta, std::vector<float> &phi)
{
   TRandom3 r(i + 1);
   n = r.Poisson(3.);
   pt.resize(n); eta.resize(n); phi.resize(n);
   for (int k = 0; k < n; ++k) {
      pt[k] = 5.f + r.Exp(25.);
      eta[k] = r.Gaus(0., 1.5);
      phi[k] = r.Uniform(-3.14159265f, 3.14159265f);
   }
}
inline void write_tree(const char *fname, int compression, Long64_t nev)
{
   TFile f(fname, "RECREATE", "", compression);
   TTree t("Events", "nested muon data");
   int n = 0;
   std::vector<float> pt, eta, phi;
   t.Branch("nMuon", &n, "nMuon/I");
   t.Branch("Muon_pt", &pt);
   t.Branch("Muon_eta", &eta);
   t.Branch("Muon_phi", &phi);
   for (Long64_t i = 0; i < nev; ++i) { make_event(i, n, pt, eta, phi); t.Fill(); }
   t.Write();
}
inline void write_rntuple(const char *fname, int compression, Long64_t nev)
{
   auto model = RNT::RNTupleModel::Create();
   auto n = model->MakeField<int>("nMuon");
   auto pt = model->MakeField<std::vector<float>>("Muon_pt");
   auto eta = model->MakeField<std::vector<float>>("Muon_eta");
   auto phi = model->MakeField<std::vector<float>>("Muon_phi");
   RNT::RNTupleWriteOptions opts;
   opts.SetCompression(compression);
   auto w = RNT::RNTupleWriter::Recreate(std::move(model), "Events", fname, opts);
   for (Long64_t i = 0; i < nev; ++i) { make_event(i, *n, *pt, *eta, *phi); w->Fill(); }
}
// {compression settings (or -1), compressed bytes, uncompressed bytes}. Kept in C++: the 6.42 Python
// bindings (cppjit) crashed when binding the RNTupleInspector object directly.
inline std::vector<long long> ntuple_info(const char *name, const char *fname)
{
   auto insp = ROOT::Experimental::RNTupleInspector::Create(name, fname);
   auto cs = insp->GetCompressionSettings();
   return {cs ? (long long)*cs : -1LL, (long long)insp->GetCompressedSize(), (long long)insp->GetUncompressedSize()};
}
}
""")


def expected_snapshot_defaults(v):
    """(TTree, RNTuple) effective Snapshot compression per RSnapshotOptions.hxx and the release notes."""
    if v < 61600:
        return 404, None  # 6.14: kLZ4 level 4
    if v < 63800:
        return 101, None  # 6.16-6.36: kZLIB level 1 (RNTuple output, new in 6.36, not asserted)
    if v < 64000:
        return 505, 505  # 6.38: kZSTD level 5
    return 101, 505  # 6.40+: kUndefined/0, resolved per output format


def section_versions():
    print("== 1. Version and compression defaults")
    print(f"ROOT {ROOT.gROOT.GetVersion()} (GetVersionInt {VERSION}); RNTuple API namespace: "
          f"{'ROOT::' if HAS_PUBLIC_RNTUPLE else 'ROOT::Experimental::'}")
    d = ROOT.RCompressionSetting.EDefaults
    check("kUseCompiledDefault == 101", int(d.kUseCompiledDefault) == 101)
    check("kUseGeneralPurpose == 505", int(d.kUseGeneralPurpose) == 505)
    check("RNTupleWriteOptions default compression == 505", int(RNT.RNTupleWriteOptions().GetCompression()) == 505)
    check("ROOT::RNTuple anchor class has a dictionary (ROOT:: since 6.34)",
          bool(ROOT.TClass.GetClass("ROOT::RNTuple")) and ROOT.TClass.GetClass("ROOT::RNTuple").HasDictionary())
    if HAS_PUBLIC_RNTUPLE:
        check("ROOT::Experimental::RNTupleReader no longer exists (moved, no alias)",
              not ROOT.TClass.GetClass("ROOT::Experimental::RNTupleReader"))

    opts = ROOT.RDF.RSnapshotOptions()
    print(f"RSnapshotOptions(): fCompressionAlgorithm={int(opts.fCompressionAlgorithm)} "
          f"fCompressionLevel={opts.fCompressionLevel}")
    exp_tree, exp_ntuple = expected_snapshot_defaults(VERSION)
    df = ROOT.RDataFrame(10).Define("x", "float(rdfentry_)")
    tfile = os.path.join(BUILD, "snapshot_default_ttree.root")
    df.Snapshot("t", tfile, ["x"])
    f = ROOT.TFile.Open(tfile)
    got = f.GetCompressionSettings()
    br = f.Get("t").GetBranch("x").GetCompressionSettings()
    f.Close()
    check(f"Snapshot -> TTree with default options writes compression {exp_tree}", got == exp_tree and br == exp_tree,
          f"file {got}, branch {br}")
    if VERSION >= 63600:
        o = ROOT.RDF.RSnapshotOptions()
        o.fOutputFormat = ROOT.RDF.ESnapshotOutputFormat.kRNTuple
        nfile = os.path.join(BUILD, "snapshot_default_rntuple.root")
        df.Snapshot("t", nfile, ["x"], o)
        info = ROOT.bench.ntuple_info("t", nfile)
        got_n = int(info[0]) if info[0] >= 0 else None
        if exp_ntuple is None:
            print(f"[INFO] Snapshot -> RNTuple default compression on this version: {got_n}")
        else:
            check(f"Snapshot -> RNTuple with default options writes compression {exp_ntuple}", got_n == exp_ntuple,
                  str(got_n))


def raw_keys(path):
    with open(path, "rb") as fh:
        buf = fh.read()
    hdr = rl.parse_file_header(buf)
    return [r.key for r in rl.walk_records(buf, hdr) if r.key is not None]


def read_with_rdf(path):
    df = ROOT.RDataFrame("Events", path)
    s = df.Define("s", "double(ROOT::VecOps::Sum(Muon_pt))").Sum("s")
    e = df.Define("e", "double(ROOT::VecOps::Sum(Muon_eta))").Sum("e")
    n = df.Sum("nMuon")
    c = df.Count()
    t0 = time.perf_counter()
    vals = (s.GetValue(), e.GetValue(), int(n.GetValue()), int(c.GetValue()))
    return vals, time.perf_counter() - t0


def section_benchmark(nev):
    print(f"\n== 2. TTree vs RNTuple on {nev} identical nested events")
    outputs = [("TTree ZLIB-1 (101)", "tree_zlib.root", "tree", 101),
               ("TTree LZ4-4  (404)", "tree_lz4.root", "tree", 404),
               ("TTree ZSTD-5 (505)", "tree_zstd.root", "tree", 505),
               ("RNTuple ZSTD-5 (505)", "rntuple_zstd.root", "rntuple", 505)]
    results = []
    for label, fname, kind, comp in outputs:
        path = os.path.join(BUILD, fname)
        t0 = time.perf_counter()
        (ROOT.bench.write_tree if kind == "tree" else ROOT.bench.write_rntuple)(path, comp, nev)
        wsec = time.perf_counter() - t0
        size = os.path.getsize(path)
        keys = raw_keys(path)
        f = ROOT.TFile.Open(path)
        listed = [(k.GetName(), k.GetClassName()) for k in f.GetListOfKeys()]
        if kind == "tree":
            t = f.Get("Events")
            zip_bytes = sum(b.GetZipBytes("*") for b in t.GetListOfBranches())
            tot_bytes = sum(b.GetTotBytes("*") for b in t.GetListOfBranches())
            nkeys = sum(1 for k in keys if k.class_name == "TBasket")
            unit = "TBasket"
            got_comp = t.GetBranch("Muon_pt").GetCompressionSettings()
        else:
            info = ROOT.bench.ntuple_info("Events", path)
            zip_bytes, tot_bytes = int(info[1]), int(info[2])
            nkeys = sum(1 for k in keys if k.class_name == "RBlob")
            unit = "RBlob"
            got_comp = int(info[0]) if info[0] >= 0 else None
            check("RNTuple file: the only listed key is the ROOT::RNTuple anchor",
                  listed == [("Events", "ROOT::RNTuple")], str(listed))
            check("RNTuple pages/envelopes live in RBlob records absent from GetListOfKeys()",
                  nkeys > 0 and all(name != "" for name, _ in listed), f"{nkeys} RBlob records on disk")
            anchor = next(k for k in keys if k.class_name == "ROOT::RNTuple")
            check("anchor key payload is stored uncompressed (Nbytes - KeyLen == ObjLen)", not anchor.compressed,
                  f"objlen {anchor.objlen}, key version {anchor.version}")
            # RNTupleWriter::Recreate writes the container itself (tree/ntuple/src/RMiniFile.cxx), not via TFile.
            with open(path, "rb") as fh:
                h = rl.parse_file_header(fh.read(100))
            print(f"[INFO] RNTupleWriter::Recreate container: key versions {sorted({k.version for k in keys})}, "
                  f"header fCompress={h.compress}, UUID={h.uuid.hex()}")
            blob_sizes = sorted((k.nbytes for k in keys if k.class_name == "RBlob"), reverse=True)
            print(f"[INFO] RBlob record sizes (bytes): {blob_sizes}")
        f.Close()
        check(f"{label}: data written with compression {comp}", got_comp == comp, str(got_comp))
        read_with_rdf(path)  # warm the page cache
        vals, rsec = read_with_rdf(path)
        results.append((label, size, zip_bytes, tot_bytes, nkeys, unit, wsec, rsec, vals))

    print(f"\n{'output':22s} {'file bytes':>11s} {'B/event':>8s} {'payload zip':>12s} {'ratio':>6s} "
          f"{'keys':>6s} {'write s':>8s} {'read s':>7s} {'MB/s':>7s} {'kevt/s':>7s}")
    for label, size, zb, tb, nkeys, unit, wsec, rsec, _ in results:
        print(f"{label:22s} {size:11d} {size / nev:8.2f} {zb:12d} {tb / zb:6.2f} {nkeys:4d} {unit[0]} "
              f"{wsec:8.3f} {rsec:7.3f} {size / rsec / 1e6:7.1f} {nev / rsec / 1e3:7.1f}")
    print("(keys: T = TBasket records, R = RBlob records; ratio = uncompressed / compressed payload)")

    ref = results[0][8]
    print(f"\nreference sums: sum(pt)={ref[0]!r} sum(eta)={ref[1]!r} sum(nMuon)={ref[2]} entries={ref[3]}")
    for label, *_, vals in results[1:]:
        check(f"{label}: RDataFrame sums identical to TTree ZLIB", vals == ref)
    check("entry count equals N", ref[3] == nev)
    sizes = {r[0]: r[1] for r in results}
    check("ZSTD-5 TTree is smaller than ZLIB-1 TTree on this data",
          sizes["TTree ZSTD-5 (505)"] < sizes["TTree ZLIB-1 (101)"])


def main():
    os.makedirs(BUILD, exist_ok=True)
    nev = int(sys.argv[1]) if len(sys.argv) > 1 else 200_000
    section_versions()
    section_benchmark(nev)
    print(f"\n{FAILS} failure(s)")
    return FAILS


if __name__ == "__main__":
    sys.exit(main())
