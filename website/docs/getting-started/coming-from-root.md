---
sidebar_position: 4
---

# Coming from ROOT or uproot

The same tasks in three languages. Names follow Rust conventions in rhizoid:
there is no `T`, `f` or `k` prefix anywhere in the API. The names stored *in*
files are unchanged (`TH1D`, `fEntries`).

## Reading

| Task | ROOT (C++) | uproot (Python) | rhizoid (Rust) |
|---|---|---|---|
| Open | `TFile f("a.root")` | `f = uproot.open("a.root")` | `let f = File::open("a.root")?` |
| Open, with options | – | `uproot.open("a.root", …)` | `ReadOptions::new().limits(ReadLimits::untrusted()).open("a.root")?` |
| List keys | `f.ls()` | `f.keys()` | `f.keys()` |
| Directory | `f.GetDirectory("a/b")` | `f["a/b"]` | `f.root().subdir("a/b")?` |
| Histogram | `f.Get<TH1D>("h")` | `f["h"]` | `f.get::<Hist1<f64>>("h")?` |
| Any object | `f.Get("x")` | `f["x"]` | `f.get_dyn("x")?` |
| A member | `x->fValue` | `x.member("fValue")` | `x.member("fValue")?` |
| Tree | `f.Get<TTree>("t")` | `f["t"]` | `f.tree("t")?` |
| One branch | `SetBranchAddress` and a loop | `t["x"].array()` | `t.column::<f32>("x")?.read(..)?` |
| Some entries | a loop from `a` to `b` | `entry_start=a, entry_stop=b` | `.read(a..b)?` |
| Jagged branch | `TTreeReaderArray<float>` | an awkward array | `t.column::<Vec<f32>>("x")?` |
| Several branches | `TTreeReader` | `t.iterate([...])` | `t.reader().projection([...]).build()?` |
| Rows | `TTreeReader` | – | `t.rows::<Event>()?` |
| Several files | `TChain` | `uproot.iterate("*.root:t")` | `Chain::glob("*.root", "t")?` |
| Some branches | `SetBranchStatus("Muon_*", 1)` | `filter_name="Muon_*"` | `.projection("Muon_*")` |
| An STL collection | `f.Get<std::vector<float>>("v")` | – | `f.get::<Vec<f32>>("v")?` |
| RNTuple | `RNTupleReader::Open` | `f["nt"]` | `f.rntuple("nt")?` |
| Remote | `TFile::Open("root://…")` | `uproot.open("root://…")` | `File::open_url("root://…")?` |
| RNTuples of several files | `RNTupleProcessor::CreateChain` | – | `RNTupleChain::glob("*.root", "nt")?` |
| A branch's type | `b->GetLeaf("x")->GetTypeName()` | `t["x"].interpretation` | `t.find_branch("x")` (an `Option`), then `.field_type()?` |
| A branch whose name repeats | `t->FindBranch("b.fX")` | `t["b/fX"]` | `t.column::<i32>("b/fX")?` |
| Describe a tree | `t->Print()` | `t.show()` | `println!("{t}")`, or `rhizoid tree a.root:t` |

## Writing

| Task | ROOT (C++) | uproot (Python) | rhizoid (Rust) |
|---|---|---|---|
| New file | `TFile f("a.root", "RECREATE")` | `uproot.recreate("a.root")` | `FileWriter::create("a.root")?` |
| New file, the old one kept until it is complete | – | – | `WriteOptions::new().replace_on_finish(true).create("a.root")?` |
| Add to a file | `"UPDATE"` | `uproot.update` | `FileWriter::update("a.root")?` |
| Object | `h.Write()` | `f["h"] = h` | `f.put("h", &h)?` |
| Directory | `f.mkdir("a/b")` | `f.mkdir("a/b")` | `f.mkdir("a/b")?` |
| Tree | `TTree`, `Branch`, `Fill` | `f.mktree` | `f.tree::<Event>("t", TreeOptions::new())?` |
| RNTuple | `RNTupleWriter` | `f.mkrntuple` | `f.rntuple::<Event>("nt", RNTupleOptions::new())?` |
| Columns at hand | – | `f["t"] = {"x": x}` | `f.put_tree("t", [("x", x.into())], TreeOptions::new())?` |
| Add a branch | `t->Branch(…)`, `b->Fill()` | `f.add_branches("t", {…})` | `IfExists::AddBranches` |
| Compression | `SetCompressionSettings(505)` | `compression=uproot.ZSTD(5)` | `WriteOptions::new().compression(Compression::zstd::<5>()).create("a.root")?` |

## Types

| C++ member | Branch leaf | Rust |
|---|---|---|
| `Bool_t` | `/O` | `bool` |
| `Char_t`, `UChar_t` | `/B`, `/b` | `i8`, `u8` |
| `Short_t`, `UShort_t` | `/S`, `/s` | `i16`, `u16` |
| `Int_t`, `UInt_t` | `/I`, `/i` | `i32`, `u32` |
| `Long64_t`, `ULong64_t` | `/L`, `/l` | `i64`, `u64` |
| `Float_t`, `Float16_t` | `/F`, `/f` | `f32` |
| `Double_t`, `Double32_t` | `/D`, `/d` | `f64` |
| `Float_t x[3]` | `x[3]/F` | `[f32; 3]` |
| `Float_t x[n]`, `std::vector<float>` | `x[n]/F` | `Vec<f32>` |
| `char*`, `TString`, `std::string` | `/C` | `String` |
| a class, nested vectors, maps | – | `Value` (in rows, your type that derives `Root`, or `Vec`, `BTreeMap`, …) |

A branch reads as its own type, or as a wider one that holds all its values: a `/F`
branch as `f32` or `f64`, an `/I` one as `i32`, `i64` or `f64`. Anything that could lose
a value is an error. That is deliberate: convert once you have it.

## Histograms

| ROOT | rhizoid |
|---|---|
| `TH1C`, `TH1S`, `TH1I`, `TH1L`, `TH1F`, `TH1D` | `Hist1<i8>`, `<i16>`, `<i32>`, `<i64>`, `<f32>`, `<f64>` |
| `TH2*`, `TH3*` | `Hist2<…>`, `Hist3<…>` |
| `TProfile`, `TProfile2D`, `TProfile3D` | `Profile1`, `Profile2`, `Profile3` |
| `TGraph`, `TGraphErrors`, `TGraphAsymmErrors` | `Graph`, `GraphErrors`, `GraphAsymErrors` |
| `TF1` | `Function1` (read, built from a formula or sampled points, written; not evaluated) |
| `TNamed`, `TObjString`, `TAxis` | `Named`, `StringObject`, `Axis` |
| `h->GetBinContent(i)` | `h.values_flow()[i]` (0 is the underflow) |
| `h->GetBinError(i)` | `h.sumw2()[i].sqrt()` when `sumw2` is stored |
| `h->Fill`, `h->Fit`, `h->Draw` | not here: see [histograms](../guides/histograms.md) |

## Habits to change

- **There is no current directory.** Nothing is registered anywhere: a tree or
  a histogram belongs to the variable that holds it.
- **Reads take `&self`.** A `File`, a `Tree` and an `RNTuple` can be shared
  between threads and cloned by copying an `Arc`. There is no
  `EnableThreadSafety`.
- **Nothing is written behind your back.** No data is written when a value goes
  out of scope: a tree is completed by its writer's `finish`, and a file closed by
  its own `finish`.
  A writer dropped before `finish` writes nothing, and the file's `finish` fails,
  naming it. An error is returned, not printed.
- **Errors are values.** A truncated file gives an `Error` with a kind, a byte
  offset and an object path. Nothing aborts.
