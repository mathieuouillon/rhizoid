//! Collections of strings in trees: a `Vec<String>` is a branch of
//! `std::vector<std::string>`, kept whole as ROOT writes it. Read back as
//! written, extended in an update, and (with `RHIZOID_ROOT`) read by ROOT.

#![cfg(feature = "derive")]

use std::path::PathBuf;

use rhizoid_io::tree::TreeOptions;
use rhizoid_io::{File, FileWriter, ReadOptions, Root, UpdateOptions, WriteOptions};

#[derive(Root, Clone, Debug, PartialEq)]
struct Event {
    run: i32,
    names: Vec<String>,
    #[root(count = "n")]
    pt: Vec<f32>,
    groups: Vec<Vec<String>>,
    tag: String,
}

fn event(i: i32) -> Event {
    Event {
        run: i,
        names: (0..i % 4)
            .map(|k| {
                if k == 3 {
                    // Longer than the one-byte length holds.
                    format!("{i}:").repeat(120)
                } else {
                    format!("name {i}.{k}")
                }
            })
            .collect(),
        pt: (0..i % 3)
            .map(|k| 0.5 * f32::from(i16::try_from(k).expect("small")))
            .collect(),
        groups: (0..i % 3)
            .map(|k| (0..k + i % 2).map(|j| format!("g{i}/{k}/{j}")).collect())
            .collect(),
        tag: format!("tag {i}"),
    }
}

struct Dir(PathBuf);

impl Dir {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!("rhizoid-strings-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&p).expect("temp dir");
        Self(p)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

fn rows(file: &File) -> Vec<Event> {
    file.tree("events")
        .expect("tree")
        .rows::<Event>()
        .expect("rows")
        .collect::<rhizoid_io::Result<_>>()
        .expect("read")
}

#[test]
fn collections_of_strings_round_trip_in_a_tree() {
    let dir = Dir::new("round");
    let path = dir.0.join("strings.root");
    let written: Vec<Event> = (0..900).map(event).collect();
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let options = TreeOptions::new().cluster_entries(64).basket_bytes(700);
    let mut tree = f.tree::<Event>("events", options).expect("write");
    tree.extend(&written[..500]).expect("write");
    tree.finish().expect("write");
    f.finish().expect("write");
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("extend");
    let mut tree = f
        .tree::<Event>(
            "events",
            TreeOptions::new().if_exists(rhizoid_io::IfExists::Extend),
        )
        .expect("extend");
    tree.extend(&written[500..]).expect("extend");
    tree.finish().expect("extend");
    f.finish().expect("extend");

    let file = File::open(&path, ReadOptions::new()).expect("open");
    assert!(file.check().expect("check").is_ok());
    assert_eq!(rows(&file), written);
    let tree = file.tree("events").expect("tree");
    // Many baskets, in two sessions: the entries are found from their
    // offsets in each.
    let names = tree.find_branch("names").expect("names");
    assert!(names.num_baskets() > 5, "{} baskets", names.num_baskets());
    // Without the row type, a branch reads as lists of strings.
    let column = tree.read("names", 1..3).expect("read");
    assert!(format!("{column:?}").contains("name 2.1"), "{column:?}");
}

/// ROOT reads both branches: `std::vector<std::string>` needs nothing, the
/// collection of collections a dictionary, as one ROOT wrote would.
#[test]
fn root_reads_collections_of_strings_from_a_tree() {
    let Ok(root) = std::env::var("RHIZOID_ROOT") else {
        return;
    };
    let dir = Dir::new("root");
    let path = dir.0.join("strings.root");
    let written: Vec<Event> = (0..120).map(event).collect();
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    let mut tree = f
        .tree::<Event>("events", TreeOptions::new())
        .expect("write");
    tree.extend(&written).expect("write");
    tree.finish().expect("write");
    f.finish().expect("write");
    let script = dir.0.join("read.C");
    std::fs::write(
        &script,
        r#"#include <string>
#include <vector>
void read(const char *path) {
  gInterpreter->GenerateDictionary("vector<vector<string> >", "vector;string");
  TFile f(path);
  auto t = f.Get<TTree>("events");
  std::vector<std::string> *names = nullptr;
  std::vector<std::vector<std::string>> *groups = nullptr;
  int run = 0;
  t->SetBranchAddress("run", &run);
  t->SetBranchAddress("names", &names);
  t->SetBranchAddress("groups", &groups);
  printf("ENTRIES %lld RECOVERED %d\n", t->GetEntries(), f.TestBit(TFile::kRecovered) ? 1 : 0);
  for (Long64_t i = 0; i < t->GetEntries(); ++i) {
    t->GetEntry(i);
    size_t chars = 0;
    for (auto &n : *names) chars += n.size();
    printf("ROW %d names %zu %zu", run, names->size(), chars);
    if (!names->empty()) printf(" [%s]", names->front().c_str());
    printf(" groups");
    for (auto &g : *groups) { printf(" ("); for (auto &s : g) printf("[%s]", s.c_str()); printf(")"); }
    printf("\n");
  }
}
"#,
    )
    .expect("macro");
    let out = std::process::Command::new(root)
        .args(["-b", "-q", "-l"])
        .arg(format!("{}(\"{}\")", script.display(), path.display()))
        .current_dir(&dir.0)
        .output()
        .expect("run root");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stdout}\n{stderr}");
    assert!(!stderr.contains("Error in <"), "{stderr}");
    assert!(
        stdout.contains("ENTRIES 120 RECOVERED 0"),
        "{stdout}\n{stderr}"
    );
    for row in &written {
        use std::fmt::Write as _;
        let chars: usize = row.names.iter().map(String::len).sum();
        let mut line = format!("ROW {} names {} {chars}", row.run, row.names.len());
        if let Some(first) = row.names.first() {
            let _ = write!(line, " [{first}]");
        }
        line.push_str(" groups");
        for group in &row.groups {
            line.push_str(" (");
            for s in group {
                let _ = write!(line, "[{s}]");
            }
            line.push(')');
        }
        line.push('\n');
        assert!(stdout.contains(&line), "{line} in\n{stdout}");
    }
}
