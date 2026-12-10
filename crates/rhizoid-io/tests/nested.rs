//! Nested arrays (`Vec<Vec<T>>` in a row): a collection kept whole in a
//! tree, nested fields in an `RNTuple`; read back as written, and by ROOT.

use std::path::PathBuf;

use rhizoid_io::ntuple::RNTupleOptions;
use rhizoid_io::tree::TreeOptions;
use rhizoid_io::{File, FileWriter, ReadOptions, Root, UpdateOptions, WriteOptions};

#[derive(Root, Clone, Debug, PartialEq)]
struct Event {
    run: i32,
    hits: Vec<Vec<f32>>,
    ids: Vec<Vec<i64>>,
    flags: Vec<Vec<bool>>,
    label: String,
}

fn event(i: u8) -> Event {
    let arrays = usize::from(i % 4);
    Event {
        run: i32::from(i),
        hits: (0..arrays)
            .map(|j| {
                (0..=j)
                    .map(|k| f32::from(i) + 0.5 * f32::from(u8::try_from(k).expect("small")))
                    .collect()
            })
            .collect(),
        // Empty arrays inside, and entries without any.
        ids: (0..arrays)
            .map(|j| {
                if j == 1 {
                    Vec::new()
                } else {
                    vec![i64::from(i) << 40, -1]
                }
            })
            .collect(),
        flags: vec![vec![i.is_multiple_of(2); usize::from(i % 3)]],
        label: format!("e{i}"),
    }
}

fn dir(tag: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("rhizoid-nested-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&p).expect("temp dir");
    p
}

#[test]
fn nested_arrays_are_written_and_read_back() {
    let dir = dir("round");
    let path = dir.join("f.root");
    let events: Vec<Event> = (0..90).map(event).collect();
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let options = TreeOptions::new().cluster_entries(25).basket_bytes(300);
    let mut tree = f.tree::<Event>("t", options).expect("write");
    let mut ntuple = f
        .rntuple::<Event>("nt", RNTupleOptions::new())
        .expect("write");
    tree.extend(&events).expect("write");
    ntuple.extend(&events).expect("write");
    tree.finish().expect("write");
    ntuple.finish().expect("write");
    f.finish().expect("write");

    let file = File::open(&path, ReadOptions::new()).expect("open");
    assert!(file.check().expect("check").is_ok());
    assert_eq!(file.diagnostics().len(), 0, "{:?}", file.diagnostics());
    let tree = file.tree("t").expect("tree");
    assert_eq!(
        tree.find_branch("hits").expect("hits").class_name(),
        "TBranchElement"
    );
    let rows = |rows: rhizoid_io::Result<Vec<Event>>| rows.expect("read");
    assert_eq!(rows(tree.rows::<Event>().expect("rows").collect()), events);
    let ntuple = file.rntuple("nt").expect("rntuple");
    assert_eq!(
        rows(ntuple.rows::<Event>().expect("rows").collect()),
        events
    );
    // Part of the entries, across clusters and baskets.
    let part: Vec<Event> = rows(
        tree.reader()
            .selection(20..60)
            .rows::<Event>()
            .expect("rows")
            .collect(),
    );
    assert_eq!(part, events[20..60]);

    // An update extends both.
    let more: Vec<Event> = (90..120).map(event).collect();
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("update");
    let mut tree = f
        .tree::<Event>(
            "t",
            TreeOptions::new().if_exists(rhizoid_io::IfExists::Extend),
        )
        .expect("update");
    let mut ntuple = f
        .rntuple::<Event>(
            "nt",
            RNTupleOptions::new().if_exists(rhizoid_io::IfExists::Extend),
        )
        .expect("update");
    tree.extend(&more).expect("update");
    ntuple.extend(&more).expect("update");
    tree.finish().expect("update");
    ntuple.finish().expect("update");
    f.finish().expect("update");
    let file = File::open(&path, ReadOptions::new()).expect("open");
    assert!(file.check().expect("check").is_ok());
    let all: Vec<Event> = events.iter().chain(&more).cloned().collect();
    assert_eq!(
        rows(
            file.tree("t")
                .expect("t")
                .rows::<Event>()
                .expect("rows")
                .collect()
        ),
        all
    );
    assert_eq!(
        rows(
            file.rntuple("nt")
                .expect("nt")
                .rows::<Event>()
                .expect("rows")
                .collect()
        ),
        all
    );

    if let Ok(root) = std::env::var("RHIZOID_ROOT") {
        root_reads(&root, &path, &all);
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// ROOT reads the tree (with the dictionary it needs for a collection of
/// collections) and the `RNTuple`, and sums what we wrote.
fn root_reads(root: &str, path: &std::path::Path, events: &[Event]) {
    let script = path.with_file_name("read_nested.C");
    std::fs::write(
        &script,
        r#"#include <ROOT/RNTupleReader.hxx>
void read_nested(const char *path) {
   gInterpreter->GenerateDictionary("vector<vector<float> >;vector<vector<Long64_t> >;vector<vector<bool> >", "vector");
   auto f = TFile::Open(path);
   auto t = f->Get<TTree>("t");
   std::vector<std::vector<float>> *hits = nullptr;
   std::vector<std::vector<Long64_t>> *ids = nullptr;
   std::vector<std::vector<bool>> *flags = nullptr;
   t->SetBranchAddress("hits", &hits);
   t->SetBranchAddress("ids", &ids);
   t->SetBranchAddress("flags", &flags);
   double sum = 0; long long arrays = 0, idsum = 0, set = 0;
   for (Long64_t i = 0; i < t->GetEntries(); ++i) {
      t->GetEntry(i);
      arrays += hits->size();
      for (auto &h : *hits) for (auto x : h) sum += x;
      for (auto &a : *ids) for (auto x : a) idsum += x >> 40;
      for (auto &a : *flags) for (bool x : a) set += x;
   }
   printf("TREE %lld %lld %.2f %lld %lld\n", t->GetEntries(), arrays, sum, idsum, set);

   auto nt = ROOT::RNTupleReader::Open("nt", path);
   auto vh = nt->GetView<std::vector<std::vector<float>>>("hits");
   auto vi = nt->GetView<std::vector<std::vector<std::int64_t>>>("ids");
   sum = 0; arrays = 0; idsum = 0;
   for (auto i : nt->GetEntryRange()) {
      arrays += vh(i).size();
      for (auto &h : vh(i)) for (auto x : h) sum += x;
      for (auto &a : vi(i)) for (auto x : a) idsum += x >> 40;
   }
   printf("NTUPLE %llu %lld %.2f %lld\n", (unsigned long long)nt->GetNEntries(), arrays, sum, idsum);
}
"#,
    )
    .expect("macro");
    let out = std::process::Command::new(root)
        .current_dir(path.parent().expect("dir"))
        .args(["-b", "-q", "-l"])
        .arg(format!("{}(\"{}\")", script.display(), path.display()))
        .output()
        .expect("run root");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let arrays: usize = events.iter().map(|e| e.hits.len()).sum();
    let sum: f64 = events
        .iter()
        .flat_map(|e| e.hits.iter().flatten())
        .map(|&x| f64::from(x))
        .sum();
    // `-1 >> 40` is -1: one for each array of two, less the run it adds.
    let idsum: i64 = events
        .iter()
        .flat_map(|e| e.ids.iter().flatten())
        .map(|&x| x >> 40)
        .sum();
    let set = events
        .iter()
        .flat_map(|e| e.flags.iter().flatten())
        .filter(|&&x| x)
        .count();
    let n = events.len();
    assert!(
        stdout.contains(&format!("TREE {n} {arrays} {sum:.2} {idsum} {set}")),
        "{stdout}{stderr}"
    );
    assert!(
        stdout.contains(&format!("NTUPLE {n} {arrays} {sum:.2} {idsum}")),
        "{stdout}{stderr}"
    );
    assert!(
        !stderr.contains("Error") && !stderr.contains("Warning"),
        "{stderr}"
    );
}
