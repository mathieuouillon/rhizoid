# A tour of rhizoid

Most of the library in one page; the API documentation
(`cargo doc --open -p rhizoid-io --all-features`) has the rest. The pieces
below are excerpts: each assumes the ones before it.

```rust
use rhizoid_io::objects::{Axis, Hist1, Histogram};

// Objects are data models, as uproot's: build one from data (cells with
// under- and overflow, sums of squares, statistics)…
let h = Hist1::<f64>::new("h_pt", "p_{T}", Axis::uniform(4, 0.0, 200.0)?)
    .with_values_flow(vec![0.0, 3.0, 9.0, 4.0, 1.0, 2.0])?;
rhizoid_io::create("out.root", |f| f.put("h_pt", &h))?;

// …and read it back, typed or not: TH1/TH2/TH3 of every cell type,
// profiles, graphs, TF1, TNamed, TObjString.
let file = rhizoid_io::File::open("out.root")?;
let h: Hist1<f64> = file.get("h_pt")?;
println!("{} entries, cells {:?}", h.entries(), h.values());
let axes = h.axes();                       // `Histogram`: for histogram libraries
let obj = file.get_dyn("h_pt")?;           // any class, from its description
let color = obj.member("fLineColor")?;     // members by name, through bases

// TTree columns, typed and checked once when the branch is opened.
use rhizoid_io::columnar::Jagged;
let tree = file.tree("Events")?;
let met: Vec<f32> = tree.branch::<f32>("MET_pt")?.read(..)?;
let muons = tree.branch::<Jagged<f32>>("Muon_pt")?.read(0..1000)?;
for pts in &muons { /* pts: &[f32] */ }

// Several branches, selected entries, one batch per cluster.
use rhizoid_io::tree::EntrySelection;
let cut = EntrySelection::from_entry_list(&[3, 17, 42_000]);
for batch in tree.reader().projection(["MET_pt", "Muon_pt"])?.selection(&cut)?.build() {
    let met: Vec<f32> = batch?.get::<f32>("MET_pt")?;
}

// RNTuple fields, with the same column types and selections.
let nt = file.rntuple("Events")?;
let pts = nt.field::<Jagged<f32>>("Muon.pt")?.read(..)?;
let any = nt.read("Muon", 0..10)?;          // untyped: a Column

// Remote files (feature "http"): coalesced range requests, retried and checked.
let remote = rhizoid_io::File::open_url("https://example.org/data.root")?;
// XRootD (feature "xrootd"): kXR_readv vector reads, redirects followed.
let remote = rhizoid_io::File::open_url("root://eospublic.cern.ch//eos/opendata/f.root")?;

// Async (feature "async"): the same reads with .await, over any AsyncReadAt.
let file = rhizoid_io::File::open_async(rhizoid_io::io::AsyncHttpSource::open(url).await?).await?;
let tree = file.tree("Events").await?;
let met: Vec<f32> = tree.branch::<f32>("MET_pt")?.read(..).await?;   // one request
let mut stream = tree.reader().projection(["MET_pt", "Muon_pt"])?.build();
while let Some(cluster) = stream.next_cluster().await? {               // bytes in hand
    let batch = tokio::task::spawn_blocking(move || cluster.decode()).await??;
}

// User classes: written with their own description, read from any version.
#[derive(rhizoid_io::RootObject)]
#[root(class = "Hit", version = 2, rename_all = "root")]
struct Hit {
    #[root(base)] object: rhizoid_io::objects::Object,
    id: i32,                                  // int fId
    e: [f32; 3],                              // float fE[3]
    #[root(alias = "fCharge")] q: f64,        // also read from an older name
}
let hit: Hit = file.get("hit")?;

// Typed rows, checked once when opened.
#[derive(rhizoid_io::Row)]
struct Muons { #[row(rename = "nMuon")] n: u32, #[row(rename = "Muon_pt")] pt: Vec<f32> }
for m in tree.rows::<Muons>()? { let m = m?; }
for (met, pt) in tree.rows_of::<(f32, Vec<f32>), _>(["MET_pt", "Muon_pt"])? .map(Result::unwrap) {}

// Rows write flat trees: Muon_pt[nMuon]/F behind the counter nMuon/I.
#[derive(rhizoid_io::Row)]
struct Out { run: i32, #[row(rename = "Muon_pt", count = "nMuon")] pt: Vec<f32>, label: String }
rhizoid_io::create("skim.root", |f| {
    let mut t = f.tree::<Out>("Events")?;
    t.fill(&Out { run: 1, pt: vec![41.5, 20.25], label: "a".into() })?;
    t.finish()?;
    // …and RNTuples: std::int32_t, std::vector<float>, std::string fields.
    let mut n = f.rntuple::<Out>("EventsNT")?;
    n.fill(&Out { run: 1, pt: vec![41.5, 20.25], label: "a".into() })?;
    n.finish()
})?;

// User classes in trees: split branches (event.fRun, event.fHit.fId, …,
// hits.fId[hits_]), read back whole.
#[derive(rhizoid_io::Row)]
struct Rec { #[row(rename = "event.")] event: UserEvent, hits: Vec<Hit> }
for r in tree.rows::<Rec>()? { let r = r?; }

// Adding to a file, all or nothing: subdirectories, and an existing tree
// extended (a new cycle with the new entries after the old ones).
rhizoid_io::update("skim.root", |f| {
    f.mkdir("calib/run2")?.put("h_pt", &h)?;
    let mut t = f.tree::<Out>("Events")?;
    t.fill(&Out { run: 2, pt: vec![], label: "b".into() })?;
    t.finish()
})?;

// Arrow record batches (crate rhizoid-arrow).
use rhizoid_arrow::TreeExt;
for rb in tree.record_batches(["MET_pt", "Muon_pt"], rhizoid_io::tree::BatchSize::Cluster)? {
    let rb: arrow_array::RecordBatch = rb?;
}
```
