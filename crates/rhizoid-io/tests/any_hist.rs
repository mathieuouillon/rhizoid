//! Histograms of any class: read as the model of their own cells or of
//! wider ones, and written back as that class. With `RHIZOID_ROOT`, ROOT
//! reads what is written.

use std::path::{Path, PathBuf};

use rhizoid_io::objects::{Hist1, Hist2, Hist3, Histogram, Named};
use rhizoid_io::{DynObject, ErrorKind, File, FileWriter, ReadOptions, WriteOptions};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name)
}

const CLASSES: [&str; 18] = [
    "TH1C", "TH1S", "TH1I", "TH1L", "TH1F", "TH1D", "TH2C", "TH2S", "TH2I", "TH2L", "TH2F", "TH2D",
    "TH3C", "TH3S", "TH3I", "TH3L", "TH3F", "TH3D",
];

#[test]
fn any_histogram_is_read_and_written_back() {
    let dir = std::env::temp_dir().join(format!("rhizoid-any-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    let path = dir.join("h.root");
    let mut seen = std::collections::BTreeSet::new();
    for name in ["root_hists.root", "uproot_hists.root"] {
        let file = File::open(fixture(name), ReadOptions::new()).expect("open");
        for key in file.keys() {
            let read = file.get::<Box<dyn Histogram>>(key.name());
            if !CLASSES.contains(&key.class_name()) {
                let e = read.map(drop).expect_err("not a histogram");
                assert!(
                    matches!(e.kind(), ErrorKind::ClassMismatch | ErrorKind::TypeMismatch),
                    "{e}"
                );
                continue;
            }
            let h = read.expect("a histogram");
            assert_eq!(h.class_name(), key.class_name());
            assert_eq!(h.name(), key.name());
            assert_eq!(h.axes().len(), h.dimension());
            seen.insert(h.class_name().to_owned());
            let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
            f.put("h", &*h).expect("write");
            f.finish().expect("write");
            let back = File::open(&path, ReadOptions::new()).expect("open");
            let back: Box<dyn Histogram> = back.get("h").expect("back");
            assert_eq!(back.values_flow_f64(), h.values_flow_f64());
            assert_eq!(
                (back.sumw2(), back.stats(), back.title()),
                (h.sumw2(), h.stats(), h.title())
            );
        }
    }
    assert!(seen.len() > 8, "{seen:?}");
    std::fs::remove_dir_all(&dir).ok();
}

/// The cells of `key`, if they read as `T`.
fn cells<T: Histogram + rhizoid_io::FromDyn>(file: &File, key: &str) -> Option<Vec<f64>> {
    match file.get::<T>(key) {
        Ok(h) => Some(h.values_flow_f64()),
        Err(e) => {
            assert_eq!(e.kind(), ErrorKind::ClassMismatch, "{e}");
            None
        }
    }
}

#[test]
fn cells_read_as_wider_ones() {
    let file = File::open(fixture("root_hists.root"), ReadOptions::new()).expect("open");
    for key in file.keys() {
        let (name, class) = (key.name(), key.class_name());
        if !CLASSES.contains(&class) {
            assert!(cells::<Hist1<f64>>(&file, name).is_none(), "{class}");
            continue;
        }
        let own: Box<dyn Histogram> = file.get(name).expect("a histogram");
        let own = own.values_flow_f64();
        let (dim, cell) = class.strip_prefix("TH").expect("TH").split_at(1);
        let all = match dim {
            "1" => [
                cells::<Hist1<i16>>(&file, name),
                cells::<Hist1<i64>>(&file, name),
                cells::<Hist1<f32>>(&file, name),
                cells::<Hist1<f64>>(&file, name),
            ],
            "2" => [
                cells::<Hist2<i16>>(&file, name),
                cells::<Hist2<i64>>(&file, name),
                cells::<Hist2<f32>>(&file, name),
                cells::<Hist2<f64>>(&file, name),
            ],
            _ => [
                cells::<Hist3<i16>>(&file, name),
                cells::<Hist3<i64>>(&file, name),
                cells::<Hist3<f32>>(&file, name),
                cells::<Hist3<f64>>(&file, name),
            ],
        };
        let reads = match cell {
            "C" | "S" => [true, true, true, true],
            "I" => [false, true, false, true],
            "L" => [false, true, false, false],
            "F" => [false, false, true, true],
            _ => [false, false, false, true],
        };
        for (values, reads) in all.into_iter().zip(reads) {
            assert_eq!(values, reads.then(|| own.clone()), "{class}");
        }
    }
}

/// A `TH1F` read as a `TH1D` is written as one, with what else it holds.
#[test]
fn a_wider_histogram_is_written_as_its_own_class() {
    let dir = std::env::temp_dir().join(format!("rhizoid-wider-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    let path = dir.join("h.root");
    let file = File::open(fixture("root_hists.root"), ReadOptions::new()).expect("open");
    let find = |class: &str| {
        let mut keys = file.keys();
        let key = keys.find(|k| k.class_name() == class).expect(class);
        key.name().to_owned()
    };
    let (one, two) = (find("TH1F"), find("TH2F"));
    let h1: Hist1<f64> = file.get(&one).expect("a TH1F");
    let h2: Hist2<f64> = file.get(&two).expect("a TH2F");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    f.put("h1", &h1).expect("write");
    f.put("h2", &h2).expect("write");
    f.finish().expect("write");
    let back = File::open(&path, ReadOptions::new()).expect("open");
    for (name, from, class) in [("h1", &one, "TH1D"), ("h2", &two, "TH2D")] {
        let object = back.get_dyn(name).expect("back");
        assert_eq!(object.class(), class);
        let first: DynObject = file.get_dyn(from).expect("first");
        for member in ["fLineColor", "fMarkerStyle", "fEntries", "fTsumwx"] {
            assert_eq!(object.get(member), first.get(member), "{member}");
        }
    }
    if let Ok(root) = std::env::var("RHIZOID_ROOT") {
        let run = std::process::Command::new(root)
            .args(["-b", "-q", "-l", "-e"])
            .arg(format!(
                "TFile f(\"{}\"); auto a = f.Get<TH1D>(\"h1\"); auto b = f.Get<TH2D>(\"h2\"); \
                 printf(\"%g %g;\", a->GetSumOfWeights(), b->GetSumOfWeights());",
                path.display()
            ))
            .output()
            .expect("run root");
        let stderr = String::from_utf8_lossy(&run.stderr);
        assert!(
            !stderr.contains("Error") && !stderr.contains("Warning"),
            "{stderr}"
        );
        assert!(String::from_utf8_lossy(&run.stdout).contains(';'));
    }
    let e = file.get::<Named>(&one).expect_err("a histogram");
    assert_eq!(e.kind(), ErrorKind::ClassMismatch);
    std::fs::remove_dir_all(&dir).ok();
}
