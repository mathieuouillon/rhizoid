//! Objects end to end: read uproot's histograms, write ours and read them
//! back, and (optionally) cross-check both directions with uproot. An
//! object read from a file, whole or as a row's value, is written to
//! another with the class descriptions only its file has.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use rhizoid_io::objects::{Axis, Hist1, Hist2, StringObject};
use rhizoid_io::streamer::{ElementKind, StreamerElement, StreamerInfo};
use rhizoid_io::{DynObject, ErrorKind, File, FileWriter, ReadOptions, Value, WriteOptions};

#[path = "support/corpus.rs"]
mod corpus;

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!("rhizoid-obj-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&p).expect("temp dir");
        Self(p)
    }
    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

/// Written by `tests/cross/uproot_hists.py` (uproot 5.7, uncompressed).
fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/uproot_hists.root")
}

fn counting(n: usize) -> Vec<f64> {
    (0..n)
        .map(|i| f64::from(u32::try_from(i).expect("small")))
        .collect()
}

#[test]
fn reads_uproot_histograms() {
    let file = File::open(fixture(), ReadOptions::new()).expect("open");

    let h: Hist1<f64> = file.get("h_d").expect("TH1D");
    assert_eq!(h.title(), "a TH1D");
    assert_eq!(h.values_flow(), counting(12));
    assert_eq!(h.values(), &counting(12)[1..11]);
    assert_eq!(
        h.sumw2(),
        counting(12).iter().map(|v| v * 2.0).collect::<Vec<_>>()
    );
    assert_eq!(h.edges(), counting(11));
    assert_eq!(h.x_axis().title(), "x");
    let stats = h.stats();
    assert_eq!(
        (stats.entries, stats.tsumw, stats.tsumwx, stats.tsumwx2),
        (66.0, 60.0, 330.0, 2100.0)
    );

    let f: Hist1<f32> = file.get("h_f;1").expect("TH1F");
    assert_eq!(f.values().len(), 10);
    let i: Hist1<i32> = file.get("h_i").expect("TH1I");
    assert_eq!(i.values_flow().last(), Some(&11));

    let h2: Hist2<f64> = file.get("h2_d").expect("TH2D");
    assert_eq!(h2.values_flow(), counting(84));
    assert_eq!(h2.y_axis().edges(), [-1.0, -0.5, 0.0, 0.25, 0.5, 1.0]);
    assert!(h2.y_axis().is_variable());
    // In-range cell (0, 0) is global bin 1 + 12·1.
    assert_eq!(h2.values()[0], 13.0);
    let _: Hist2<f32> = file.get("h2_f").expect("TH2F");

    let note: StringObject = file.get("note").expect("TObjString");
    assert_eq!(note.as_str(), "hello rhizoid");

    let e = file.get::<Hist1<i32>>("h_f").expect_err("wrong class");
    assert_eq!(e.kind(), ErrorKind::ClassMismatch);
    assert_eq!(e.object_path(), Some("h_f"));
    assert_eq!(
        file.get_dyn("nope").expect_err("absent").kind(),
        ErrorKind::NotFound
    );
    assert_eq!(file.diagnostics(), []);

    // Members are reachable by name through the bases.
    let obj = file.get_dyn("h_d").expect("dyn");
    assert_eq!(obj.f64("fEntries").expect("entries"), 66.0);
    assert_eq!(obj.get("fLineColor"), Some(&Value::I16(602)));
    assert_eq!(obj.base("TH1").map(DynObject::class), Some("TH1"));
}

#[test]
fn written_objects_read_back() {
    let dir = TempDir::new("write");
    let path = dir.path("hists.root");

    // Models built from data, as a histogram library would hand them over.
    let cells = counting(102);
    let mut pt = Hist1::<f64>::new("h_pt", "p_{T}", Axis::uniform(100, 0.0, 200.0).expect("x"))
        .with_values_flow(cells.clone())
        .expect("cells")
        .with_sumw2(cells.iter().map(|c| c * 0.5).collect())
        .expect("sumw2");
    pt.x_axis_mut().set_title("p_{T} [GeV]");
    pt.stats_mut().entries = 5.0;
    pt.stats_mut().tsumwx = 92.8;
    let eta = Hist2::<f32>::new(
        "h_eta_phi",
        "#eta vs #phi",
        Axis::uniform(10, -2.5, 2.5).expect("x"),
        Axis::variable(&[-3.2, -1.0, 0.0, 1.0, 3.2]).expect("y"),
    )
    .with_values_flow((0..72_u8).map(f32::from).collect())
    .expect("cells");
    let mut counts = Hist1::<i32>::new("counts", "", Axis::uniform(3, 0.0, 3.0).expect("x"))
        .with_values_flow(vec![0, 0, 1, 0, 0])
        .expect("cells");

    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    f.put("h_pt", &pt).expect("write");
    f.put("h_eta_phi", &eta).expect("write");
    f.put("counts", &counts).expect("write");
    f.put("note", &StringObject::new("v1.2")).expect("write");
    // The same name again: a new cycle.
    counts.set_values_flow(vec![0, 0, 1, 1, 0]).expect("write");
    f.put("counts", &counts).expect("write");
    f.finish().expect("write");

    let file = File::open(&path, ReadOptions::new()).expect("open");
    let keys: Vec<String> = file
        .keys()
        .map(|k| format!("{};{} {}", k.name(), k.cycle(), k.class_name()))
        .collect();
    // A new cycle is listed before the older one, as ROOT lists it.
    assert_eq!(
        keys,
        [
            "h_pt;1 TH1D",
            "h_eta_phi;1 TH2F",
            "counts;2 TH1I",
            "counts;1 TH1I",
            "note;1 TObjString"
        ]
    );
    assert_eq!(
        file.root().key("h_pt", None).map(|k| k.title().to_owned()),
        Some("p_{T}".into())
    );

    let back: Hist1<f64> = file.get("h_pt").expect("h_pt");
    assert_eq!(back.values_flow(), pt.values_flow());
    assert_eq!(back.sumw2(), pt.sumw2());
    assert_eq!(back.stats(), pt.stats());
    assert_eq!(back.x_axis().title(), "p_{T} [GeV]");
    let back: Hist2<f32> = file.get("h_eta_phi").expect("h2");
    assert_eq!(back.values_flow(), eta.values_flow());
    assert_eq!(back.y_axis().edges(), [-3.2, -1.0, 0.0, 1.0, 3.2]);
    assert_eq!(
        file.get::<Hist1<i32>>("counts;1").expect("c1").values(),
        [0, 1, 0]
    );
    assert_eq!(
        file.get::<Hist1<i32>>("counts").expect("c2").values(),
        [0, 1, 1]
    );
    assert_eq!(
        file.get::<StringObject>("note").expect("note").as_str(),
        "v1.2"
    );

    let classes: Vec<String> = file
        .streamer_infos()
        .expect("infos")
        .iter()
        .map(|i| i.class_name().to_owned())
        .collect();
    for c in [
        "TH1D",
        "TH2F",
        "TH1I",
        "TObjString",
        "TH1",
        "TH2",
        "TAxis",
        "TNamed",
    ] {
        assert!(
            classes.iter().any(|x| x == c),
            "{c} not stored: {classes:?}"
        );
    }
    assert!(file.check().expect("check").is_ok());
    assert_eq!(file.diagnostics(), []);
}

#[test]
fn objects_read_from_a_file_are_written_back_unchanged() {
    let source = File::open(fixture(), ReadOptions::new()).expect("open");
    let dir = TempDir::new("copy");
    let path = dir.path("copy.root");
    let out = FileWriter::create(&path, WriteOptions::new()).expect("create");
    for name in ["h_d", "h_f", "h_i", "h2_d", "h2_f", "note"] {
        out.put(name, &source.get_dyn(name).expect("read"))
            .expect("put");
    }
    // Through a typed model too: the members it does not model survive.
    let mut h: Hist1<f64> = source.get("h_d").expect("typed");
    h.set_title("retitled");
    out.put("typed", &h).expect("put typed");
    out.finish().expect("close");

    let copy = File::open(&path, ReadOptions::new()).expect("open copy");
    for name in ["h_d", "h_f", "h_i", "h2_d", "h2_f", "note"] {
        assert_eq!(
            copy.get_dyn(name).expect("reread"),
            source.get_dyn(name).expect("read"),
            "{name}"
        );
    }
    let mut expected = source.get_dyn("h_d").expect("read");
    expected.set("fTitle", "retitled");
    assert_eq!(copy.get_dyn("typed").expect("typed"), expected);
}

/// The class a description's element needs described: a base's, or that
/// of an object or of objects pointed to.
fn needs(e: &StreamerElement) -> Option<String> {
    let kind = match e.kind() {
        ElementKind::Array { item, .. } => item.as_ref(),
        kind => kind,
    };
    match kind {
        ElementKind::Base { .. } => Some(e.name().to_owned()),
        ElementKind::Object
        | ElementKind::ObjectAny
        | ElementKind::ObjectPointer
        | ElementKind::Loop { .. } => Some(e.type_name().trim_end_matches('*').to_owned()),
        _ => None,
    }
}

fn describes(infos: &[StreamerInfo], class: &str) -> bool {
    infos.iter().any(|i| i.class_name() == class)
}

/// A `TSpline3` read from a file (`tests/cross/root_loops.C`) and written
/// to another takes along the descriptions it needs that only its file
/// has: `TArrayF`, a base of its `TH1F`, written by a hand-written
/// streamer (so not among those the object was written with) and not one
/// of the crate's own.
#[test]
fn an_object_read_takes_the_descriptions_only_its_file_has() {
    let src = File::open(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_loops.root"),
        ReadOptions::new(),
    )
    .expect("open");
    let spline: DynObject = src.get("s3").expect("s3");
    let theirs = src.streamer_infos().expect("theirs");
    assert!(describes(&theirs, "TArrayF"));

    let dir = TempDir::new("closure");
    let path = dir.path("spline.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("create");
    f.put("s3", &spline).expect("put");
    f.finish().expect("finish");

    let ours = File::open(&path, ReadOptions::new())
        .expect("open")
        .streamer_infos()
        .expect("ours");
    assert!(describes(&ours, "TSpline3"));
    assert!(describes(&ours, "TArrayF"), "TArrayF described");
    for info in &ours {
        for class in info.elements().iter().filter_map(needs) {
            assert!(
                describes(&ours, &class) || !describes(&theirs, &class),
                "{} needs {class}",
                info.class_name()
            );
        }
    }
    let back: DynObject = File::open(&path, ReadOptions::new())
        .expect("open")
        .get("s3")
        .expect("s3 back");
    assert_eq!(back, spline);
}

/// An object read as a row's `Value` keeps the descriptions of its file:
/// it is written again to a file that has none of its class.
#[test]
fn objects_read_as_row_values_are_written_again() -> rhizoid_io::Result<()> {
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_user_tree.root");
    let tree = File::open(data, ReadOptions::new())?.tree("t")?;
    let (event,) = tree
        .rows_of::<(Value,)>(["event."])?
        .next()
        .expect("a row")?;
    let event = event.as_object().expect("an object");
    assert_eq!(event.class(), "UserEvent");

    let dir = TempDir::new("row-values");
    let path = dir.path("values.root");
    let f = FileWriter::create(&path, WriteOptions::new())?;
    f.put("event", event)?;
    f.finish()?;
    let file = File::open(&path, ReadOptions::new())?;
    assert_eq!(
        file.root().key("event", None).expect("event").class_name(),
        "UserEvent"
    );
    Ok(())
}

#[test]
fn reproducible_object_files_are_byte_identical() {
    let dir = TempDir::new("repro");
    let write = |sub: &str| {
        std::fs::create_dir_all(dir.path(sub)).expect("dir");
        let path = dir.path(sub).join("h.root");
        let h = Hist1::<f64>::new("h", "t", Axis::uniform(10, 0.0, 1.0).expect("x"));
        let f = WriteOptions::default()
            .reproducible(true)
            .create(&path)
            .expect("open");
        f.put("h", &h).expect("write");
        f.finish().expect("write");
        std::fs::read(path).expect("read")
    };
    assert_eq!(write("a"), write("b"));
}

#[test]
fn put_rejects_what_it_cannot_write() {
    let dir = TempDir::new("reject");
    let out = FileWriter::create(dir.path("x.root"), WriteOptions::new()).expect("create");
    let unknown = DynObject::new("MyClass").with("fX", 1);
    assert_eq!(
        out.put("x", &unknown).expect_err("unknown class").kind(),
        ErrorKind::Unsupported
    );
    let typo = DynObject::new("TObjString").with("fStrin", "x");
    assert_eq!(
        out.put("x", &typo).expect_err("typo").kind(),
        ErrorKind::InvalidInput
    );
    let wrong = DynObject::new("TObjString").with("fString", 3.5);
    assert_eq!(
        out.put("x", &wrong).expect_err("wrong type").kind(),
        ErrorKind::InvalidInput
    );
    // Members not in the description are refused inside other objects too:
    // in a list, and behind a pointer.
    let in_list = DynObject::new("TList").with(
        "fObjects",
        Value::List(vec![Value::Object(Box::new(typo.clone()))]),
    );
    assert_eq!(
        out.put("x", &in_list).expect_err("typo in a list").kind(),
        ErrorKind::InvalidInput
    );
    let behind = |o: DynObject| DynObject::new("TAxis").with("fLabels", Value::Object(Box::new(o)));
    let e = out
        .put("x", &behind(typo))
        .expect_err("typo behind a pointer");
    assert_eq!(e.kind(), ErrorKind::InvalidInput, "{e}");
    // An error inside a member keeps its kind.
    let e = out
        .put("x", &behind(unknown))
        .expect_err("unknown class behind a pointer");
    assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
    // Where: the innermost class (not each one on the way), then the key.
    let context: Vec<String> = e.context().map(|c| format!("{c:?}")).collect();
    assert_eq!(
        context,
        [
            r#"Class("MyClass")"#,
            r#"Member("fLabels", "TAxis")"#,
            r#"Key("x")"#
        ]
    );
    let note = StringObject::new("ok");
    for bad in ["", "a/", "a;1"] {
        assert_eq!(
            out.put(bad, &note).expect_err("bad name").kind(),
            ErrorKind::InvalidPath
        );
    }
    // A failed put leaves the file writable.
    out.put("ok", &note).expect("put");
    out.finish().expect("close");
    let file = File::open(dir.path("x.root"), ReadOptions::new()).expect("open");
    assert_eq!(file.keys().count(), 1);
}

/// `KEY FIELD VALUE...` lines from `uproot_dump.py`.
fn uproot_dump(python: &str, file: &Path) -> HashMap<(String, String), String> {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/cross/uproot_dump.py");
    let out = std::process::Command::new(python)
        .arg(script)
        .arg(file)
        .output()
        .expect("run uproot_dump.py");
    assert!(
        out.status.success(),
        "uproot failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| {
            let mut parts = l.splitn(3, ' ');
            let key = parts.next()?.to_owned();
            let field = parts.next()?.to_owned();
            Some(((key, field), parts.next().unwrap_or_default().to_owned()))
        })
        .collect()
}

fn floats(s: &str) -> Vec<f64> {
    s.split_whitespace()
        .map(|x| x.parse().expect("float"))
        .collect()
}

fn field<'a>(dump: &'a HashMap<(String, String), String>, key: &str, f: &str) -> &'a str {
    dump.get(&(key.to_owned(), f.to_owned()))
        .unwrap_or_else(|| unreachable!("uproot reported no {f} for {key}"))
}

#[test]
fn uproot_cross_check_objects() {
    let Some(python) = corpus::oracle_python() else {
        return;
    };

    // uproot wrote the fixture: we read what uproot reads.
    let theirs = uproot_dump(&python, &fixture());
    let file = File::open(fixture(), ReadOptions::new()).expect("open");
    for (key, values, sumw2) in [
        (
            "h_d;1",
            file.get::<Hist1<f64>>("h_d")
                .expect("h")
                .values_flow()
                .to_vec(),
            file.get::<Hist1<f64>>("h_d").expect("h").sumw2().to_vec(),
        ),
        (
            "h2_d;1",
            file.get::<Hist2<f64>>("h2_d")
                .expect("h")
                .values_flow()
                .to_vec(),
            file.get::<Hist2<f64>>("h2_d").expect("h").sumw2().to_vec(),
        ),
    ] {
        assert_eq!(floats(field(&theirs, key, "values")), values, "{key}");
        assert_eq!(floats(field(&theirs, key, "sumw2")), sumw2, "{key}");
    }

    // We write: uproot reads our histograms identically.
    let dir = TempDir::new("oracle-obj");
    let path = dir.path("ours.root");
    let mut state = 0x2545_f491_u32;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        f64::from(state % 2400) / 100.0
    };
    let mut h1 = Hist1::<f64>::new("h1", "one", Axis::uniform(20, -1.0, 1.0).expect("x"))
        .with_values_flow((0..22).map(|_| next()).collect())
        .expect("cells")
        .with_sumw2((0..22).map(|_| next()).collect())
        .expect("sumw2");
    *h1.stats_mut() = {
        let mut s = rhizoid_io::objects::HistStats::default();
        s.entries = 1000.0;
        s.tsumw = next();
        s
    };
    let h2 = Hist2::<f64>::new(
        "h2",
        "two",
        Axis::uniform(4, 0.0, 4.0).expect("x").with_title("x"),
        Axis::variable(&[0.0, 0.5, 2.0]).expect("y").with_title("y"),
    )
    .with_values_flow((0..24).map(|_| next()).collect())
    .expect("cells");
    #[expect(clippy::cast_possible_truncation, reason = "test values fit")]
    let hf = Hist1::<f32>::new(
        "hf",
        "f",
        Axis::variable(&[0.0, 0.1, 1.0, 10.0]).expect("x"),
    )
    .with_values_flow((0..5).map(|_| next() as f32).collect())
    .expect("cells");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    f.put("h1", &h1).expect("write");
    f.put("h2", &h2).expect("write");
    f.put("hf", &hf).expect("write");
    f.put("s", &StringObject::new("from rhizoid"))
        .expect("write");
    f.finish().expect("write");
    let seen = uproot_dump(&python, &path);
    assert_eq!(field(&seen, "h1;1", "class"), "TH1D");
    assert_eq!(field(&seen, "h1;1", "title"), "one");
    assert_eq!(floats(field(&seen, "h1;1", "values")), h1.values_flow());
    assert_eq!(floats(field(&seen, "h1;1", "sumw2")), h1.sumw2());
    assert_eq!(floats(field(&seen, "h1;1", "edges0")), h1.edges());
    assert_eq!(floats(field(&seen, "h1;1", "fEntries")), [h1.entries()]);
    assert_eq!(floats(field(&seen, "h1;1", "fTsumw")), [h1.stats().tsumw]);
    assert_eq!(floats(field(&seen, "h2;1", "values")), h2.values_flow());
    assert_eq!(floats(field(&seen, "h2;1", "edges1")), [0.0, 0.5, 2.0]);
    assert_eq!(field(&seen, "h2;1", "axistitle1"), "y");
    let hf_values: Vec<f64> = hf.values_flow().iter().copied().map(f64::from).collect();
    assert_eq!(floats(field(&seen, "hf;1", "values")), hf_values);
    assert_eq!(field(&seen, "s;1", "string"), "from rhizoid");
}

/// Lists in lists, `levels` deep, each holding a string (a `TObjString`)
/// before the list inside it.
fn deep_lists(levels: usize) -> DynObject {
    wide_deep_lists(levels, 1)
}

/// Lists in lists, `levels` deep, each holding `strings` strings before
/// the list inside it.
fn wide_deep_lists(levels: usize, strings: usize) -> DynObject {
    use rhizoid_io::ToDyn;

    let mut list = DynObject::new("TList").with("fObjects", Value::List(Vec::new()));
    for _ in 1..levels {
        let note = Value::Object(Box::new(StringObject::new("level").to_dyn()));
        let mut items = vec![note; strings];
        items.push(Value::Object(Box::new(list)));
        list = DynObject::new("TList").with("fObjects", Value::List(items));
    }
    list
}

/// The error of objects nested deeper than the caller's thread holds,
/// when the option is off: it says to `set` it, and what is done to them.
fn refused(e: &rhizoid_io::Error, set: &str, verb: &str) {
    assert_eq!(e.kind(), ErrorKind::LimitExceeded, "{e}");
    let message = e.to_string();
    assert!(
        message.contains(&format!(
            "objects nest deeper than rhizoid {verb}s on the caller's thread (256 KiB of its \
             stack): set `{set}` to {verb} them"
        )),
        "{message}"
    );
}

/// Objects nested deeper than the caller's thread holds (in a debug
/// build; a release build's frames are smaller): without `deep_threads`,
/// writing and reading them stop with an error that names the option, on
/// the caller's thread, which is the only one the read runs on; with it,
/// they are written and read on threads of rhizoid's own, which the
/// reader's decoders run on too.
#[test]
fn objects_nested_deep_are_read_on_threads_only_when_asked() {
    use std::sync::{Arc, Mutex};
    use std::thread::{self, ThreadId};

    use rhizoid_io::streamer::Decoders;

    /// The threads each string is read on, and their names.
    type Seen = Arc<Mutex<Vec<(ThreadId, Option<String>)>>>;

    let dir = TempDir::new("deep-threads");
    let path = dir.path("deep.root");
    let deep = deep_lists(250);
    let refused = |e: rhizoid_io::Error, option: &str| {
        let verb = if option.starts_with("Write") {
            "write"
        } else {
            "read"
        };
        refused(&e, &format!("{option}(true)"), verb);
        assert!(e.to_string().contains("in key `deep`"), "{e}");
    };
    // In a debug build, refused; in a release build, perhaps not.
    let f = FileWriter::create(&path, WriteOptions::new()).expect("create");
    let put = f.put("deep", &deep);
    if cfg!(debug_assertions) || put.is_err() {
        refused(put.expect_err("refused"), "WriteOptions::deep_threads");
    }
    f.abort().expect("abort");
    let f = WriteOptions::new()
        .deep_threads(true)
        .create(&path)
        .expect("create");
    f.put("deep", &deep).expect("written on threads of its own");
    f.finish().expect("finish");

    let read = |options: ReadOptions| {
        let seen: Seen = Arc::default();
        let on = Arc::clone(&seen);
        let decoders = Decoders::new().register("TObjString", move |r| {
            let h = r.read_header()?;
            r.skip_to_end(h)?;
            let here = thread::current();
            let name = here.name().map(str::to_owned);
            on.lock().expect("lock").push((here.id(), name));
            Ok(Value::Null)
        });
        let file = options.decoders(decoders).open(&path).expect("open");
        let read = file.get_dyn("deep");
        let seen = seen.lock().expect("lock").clone();
        (read, seen)
    };
    let caller = thread::current().id();
    let (off, seen) = read(ReadOptions::new());
    if cfg!(debug_assertions) || off.is_err() {
        refused(off.expect_err("refused"), "ReadOptions::deep_threads");
    }
    assert_ne!(seen.len(), 0);
    assert!(seen.iter().all(|(id, _)| *id == caller), "{seen:?}");

    let (on, seen) = read(ReadOptions::new().deep_threads(true));
    let list = on.expect("read on threads of its own");
    assert_eq!(list.class(), "TList");
    assert_eq!(seen.len(), 249);
    let deep = seen
        .iter()
        .filter(|(_, name)| name.as_deref() == Some("rhizoid-deep"))
        .count();
    if cfg!(debug_assertions) {
        assert!(deep > 0, "{seen:?}");
    }
    // The others, on the caller's thread.
    assert!(
        seen.iter()
            .all(|(id, name)| *id == caller || name.as_deref() == Some("rhizoid-deep"))
    );
}

/// Each string of a list where the read goes on on threads of rhizoid's
/// own starts one, wherever that is (frames are larger in a debug build):
/// lists 250 deep of 100 strings each, deeper than 64 KiB in either build,
/// read under the default limit, and stop with an error that names it
/// under a limit of 50.
#[test]
fn objects_nested_deep_start_at_most_the_threads_of_the_limit() {
    use rhizoid_io::ReadLimits;

    let dir = TempDir::new("deep-thread-limit");
    let path = dir.path("wide.root");
    let f = WriteOptions::new()
        .deep_threads(true)
        .create(&path)
        .expect("create");
    f.put("wide", &wide_deep_lists(250, 100))
        .expect("written on threads of its own");
    f.finish().expect("finish");
    let read = |limits: ReadLimits| {
        let options = ReadOptions::new().deep_threads(true).limits(limits);
        options.open(&path).expect("open").get_dyn("wide")
    };
    assert_eq!(read(ReadLimits::new()).expect("default").class(), "TList");
    let e = read(ReadLimits::new().max_deep_threads(50)).expect_err("50 threads");
    assert_eq!(e.kind(), ErrorKind::LimitExceeded, "{e}");
    let message = e.to_string();
    assert!(
        message.contains(
            "reading this object would start more than 50 `rhizoid-deep` threads, one for \
             each value of a collection nested past where they start: set \
             `ReadLimits::max_deep_threads` higher to read it"
        ) && message.contains("in key `wide`"),
        "{message}"
    );
    // The limit set before the option, or after: the same.
    let options = ReadOptions::new()
        .limits(ReadLimits::new().max_deep_threads(50))
        .deep_threads(true);
    let file = options.open(&path).expect("open");
    assert_eq!(
        file.get_dyn("wide").expect_err("50 threads").kind(),
        ErrorKind::LimitExceeded
    );
}

/// A tree of no entries whose `fUserInfo` holds lists 250 deep, the
/// only tree of a file of its own at `path`: what an update, a merge and
/// a compaction read.
fn tree_of_deep_user_info(dir: &TempDir, path: &Path) {
    use rhizoid_io::TreeOptions;
    use rhizoid_io::columnar::{Column, Scalars};

    let empty = dir.path("empty.root");
    let f = FileWriter::create(&empty, WriteOptions::new()).expect("create");
    let x = Column::Values(Scalars::I32(Vec::new()));
    f.put_tree("t", [("x", x)], TreeOptions::new())
        .expect("tree");
    f.finish().expect("finish");
    let mut tree = File::open(&empty, ReadOptions::new())
        .expect("open")
        .get_dyn("t")
        .expect("tree");
    tree.set("fUserInfo", Value::Object(Box::new(deep_lists(250))));
    let f = WriteOptions::new()
        .deep_threads(true)
        .create(path)
        .expect("create");
    f.put("t", &tree).expect("written on threads of its own");
    f.finish().expect("finish");
}

/// An update reads objects nested deep (a tree's, to remove it) and
/// writes them on threads of rhizoid's own only when asked
/// (`UpdateOptions::deep_threads`); not asked, it says so.
#[test]
fn updates_of_objects_nested_deep_take_threads_only_when_asked() {
    use rhizoid_io::UpdateOptions;

    let dir = TempDir::new("deep-update");
    let path = dir.path("deep.root");
    tree_of_deep_user_info(&dir, &path);
    let option = "UpdateOptions::deep_threads(true)";
    let f = FileWriter::update(&path, UpdateOptions::new()).expect("update");
    let removed = f.remove("t");
    if cfg!(debug_assertions) || removed.is_err() {
        refused(&removed.expect_err("refused"), option, "read");
    }
    let put = f.put("deep", &deep_lists(250));
    if cfg!(debug_assertions) || put.is_err() {
        refused(&put.expect_err("refused"), option, "write");
    }
    f.abort().expect("abort");

    let f = UpdateOptions::new()
        .deep_threads(true)
        .update(&path)
        .expect("update");
    f.remove("t").expect("read on threads of its own");
    f.put("deep", &deep_lists(250))
        .expect("written on threads of its own");
    f.finish().expect("finish");
    let file = ReadOptions::new()
        .deep_threads(true)
        .open(&path)
        .expect("open");
    assert!(!file.contains("t"));
    assert_eq!(file.get_dyn("deep").expect("deep").class(), "TList");
}

/// A merge and a compaction read, walk and write a tree whose objects
/// nest deep on threads of rhizoid's own only when their reads ask; not
/// asked, they say how to.
#[test]
fn merges_and_compactions_of_objects_nested_deep_take_threads_only_when_asked() {
    use rhizoid_io::{CompactOptions, MergeOptions, compact, merge};

    let dir = TempDir::new("deep-merge");
    let (a, b) = (dir.path("a.root"), dir.path("b.root"));
    tree_of_deep_user_info(&dir, &a);
    std::fs::copy(&a, &b).expect("copy");
    let out = dir.path("out.root");
    let deep = || ReadOptions::new().deep_threads(true);
    let user_info = |path: &Path| {
        let file = deep().open(path).expect("open");
        let tree = file.get_dyn("t").expect("tree");
        tree.get("fUserInfo").expect("user info").clone()
    };
    let want = user_info(&a);

    let merged = merge([&a, &b], &out, MergeOptions::new());
    if cfg!(debug_assertions) || merged.is_err() {
        let e = merged.expect_err("refused");
        refused(
            &e,
            "MergeOptions::read(ReadOptions::new().deep_threads(true))",
            "handle",
        );
    }
    MergeOptions::new()
        .read(deep())
        .merge([&a, &b], &out)
        .expect("merged");
    assert_eq!(user_info(&out), want);

    let compacted = compact(&a, &out, CompactOptions::new());
    if cfg!(debug_assertions) || compacted.is_err() {
        let e = compacted.expect_err("refused");
        refused(
            &e,
            "CompactOptions::read(ReadOptions::new().deep_threads(true))",
            "handle",
        );
    }
    CompactOptions::new()
        .read(deep())
        .compact(&a, &out)
        .expect("compacted");
    assert_eq!(user_info(&out), want);
}

/// Records nested 200 deep, each of a class of its own, in a collection of
/// collections, which a tree keeps whole: written and read on threads of
/// rhizoid's own only when asked.
#[test]
fn records_nested_deep_in_a_tree_take_threads_only_when_asked() {
    use rhizoid_io::TreeOptions;
    use rhizoid_io::columnar::{Column, Scalars};

    fn chain(level: usize) -> Column {
        let field = if level == 199 {
            ("x".to_owned(), Column::Values(Scalars::I32(vec![7])))
        } else {
            ("next".to_owned(), chain(level + 1))
        };
        Column::Struct {
            name: format!("R{level}"),
            len: 1,
            fields: vec![field],
        }
    }
    let column = || {
        let items = Column::List {
            offsets: vec![0, 1],
            items: Box::new(chain(0)),
        };
        Column::List {
            offsets: vec![0, 1],
            items: Box::new(items),
        }
    };
    let dir = TempDir::new("deep-records");
    let path = dir.path("deep.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("create");
    let put = f.put_tree("t", [("v", column())], TreeOptions::new());
    if cfg!(debug_assertions) || put.is_err() {
        refused(
            &put.expect_err("refused"),
            "WriteOptions::deep_threads(true)",
            "write",
        );
    }
    f.abort().expect("abort");
    let f = WriteOptions::new()
        .deep_threads(true)
        .create(&path)
        .expect("create");
    f.put_tree("t", [("v", column())], TreeOptions::new())
        .expect("written on threads of its own");
    f.finish().expect("finish");
    let file = ReadOptions::new()
        .deep_threads(true)
        .open(&path)
        .expect("open");
    let read = file.tree("t").expect("tree").read("v", ..).expect("read");
    let Column::Objects(entries) = read else {
        unreachable!("objects: {read:?}")
    };
    let mut value = &entries[0];
    while let Value::List(items) = value {
        value = &items[0];
    }
    let mut levels = 0;
    while let Some(next) = value.as_object().and_then(|o| o.get("next")) {
        value = next;
        levels += 1;
    }
    let x = value.as_object().and_then(|o| o.get("x"));
    assert_eq!((levels, x), (199, Some(&Value::I32(7))));
}

#[path = "support/small_stack.rs"]
mod small_stack;

mod corrupted {
    use super::small_stack::{self, on_small_stack};
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(300))]

        /// Flipped bytes inside object records give errors, never panics,
        /// overflows or runaway allocations.
        #[test]
        fn decoding_corrupted_objects_never_panics(
            flips in proptest::collection::vec((0x0d8_usize..0x8ca0, any::<u8>()), 1..6),
        ) {
            let mut bytes = std::fs::read(fixture()).expect("fixture");
            for &(at, v) in &flips {
                if let Some(b) = bytes.get_mut(at) {
                    *b ^= v | 1;
                }
            }
            on_small_stack(format!("corrupted objects, flips {flips:x?}"), move || {
                let Ok(file) = small_stack::options().open_source(bytes) else {
                    return;
                };
                let names: Vec<String> = file.keys().map(|k| k.name().to_owned()).collect();
                for name in names {
                    let _ = file.get_dyn(&name);
                    let _ = file.get::<Hist1<f64>>(&name);
                }
            });
        }
    }
}

/// The object of a key of a class the file does not describe is kept as
/// its bytes, with a diagnostic, as a member of one is: walking a file
/// does not fail on it. Asked for as an object, it is refused, and says
/// why.
#[test]
fn objects_of_classes_not_described_are_kept_undecoded() {
    let dir = TempDir::new("undescribed");
    let path = dir.path("u.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    f.put("s", &StringObject::new("kept")).expect("write");
    f.finish().expect("write");
    // The class renamed where the key names it (its descriptions are
    // compressed): a class neither the file nor rhizoid describes.
    let mut bytes = std::fs::read(&path).expect("read");
    let mut renamed = 0;
    for i in 0..bytes.len().saturating_sub(10) {
        if &bytes[i..i + 10] == b"TObjString" {
            bytes[i] = b'X';
            renamed += 1;
        }
    }
    assert!(renamed > 0);
    std::fs::write(&path, &bytes).expect("write");
    let file = File::open(&path, ReadOptions::new()).expect("open");
    let raw = file.root().read_raw("s").expect("raw");
    match file.get::<Value>("s").expect("kept") {
        Value::Opaque { class, bytes } => {
            assert_eq!(class, "XObjString");
            assert_eq!(bytes, raw);
        }
        other => unreachable!("kept as bytes, not {other:?}"),
    }
    assert!(
        file.diagnostics()
            .iter()
            .any(|d| d.message().contains("no description of class XObjString")),
        "{:?}",
        file.diagnostics()
    );
    for e in [
        file.get_dyn("s").expect_err("not an object"),
        file.get::<StringObject>("s").expect_err("not a model"),
    ] {
        assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
        assert!(
            e.to_string().contains("no description of class XObjString"),
            "{e}"
        );
    }
    // Refused, it is not reported as kept.
    let refused = File::open(&path, ReadOptions::new()).expect("open");
    refused.get_dyn("s").expect_err("not an object");
    assert!(
        refused.diagnostics().is_empty(),
        "{:?}",
        refused.diagnostics()
    );
}

/// A damaged object is refused, not kept as its bytes: only an object
/// this version cannot decode is.
#[test]
fn damaged_objects_of_keys_are_not_kept() {
    let dir = TempDir::new("damaged");
    let path = dir.path("d.root");
    let f = WriteOptions::default()
        .compression(rhizoid_io::Compression::NONE)
        .create(&path)
        .expect("create");
    f.put("s", &StringObject::new("a string long enough"))
        .expect("write");
    f.finish().expect("write");
    // The object's byte count, past the end of its record.
    let mut bytes = std::fs::read(&path).expect("read");
    let at = bytes
        .windows(20)
        .position(|w| w == b"a string long enough")
        .expect("the string");
    // TObjString: byte count (4), version (2), TObject (10), length (1).
    let count = at - 17;
    bytes[count..count + 4].copy_from_slice(&0x4000_ffff_u32.to_be_bytes());
    std::fs::write(&path, &bytes).expect("write");
    let file = File::open(&path, ReadOptions::new()).expect("open");
    let e = file.get::<Value>("s").expect_err("damaged");
    assert_ne!(e.kind(), ErrorKind::Unsupported, "{e}");
}

/// A class scikit-hep-testdata's `uproot-issue-607.root` (in
/// `RHIZOID_CORPUS` or its `streamers` directory, else skipped, unless
/// `RHIZOID_CORPUS_REQUIRED` is set) does not describe, MGDO's `MGTRun`, is
/// kept as its bytes.
#[test]
fn keys_of_undescribed_classes_in_a_real_file_are_kept() {
    let Some(path) = corpus::file("uproot-issue-607.root", &["streamers"]) else {
        return;
    };
    let file = File::open(path, ReadOptions::new()).expect("open");
    match file.get::<Value>("run").expect("kept") {
        Value::Opaque { class, bytes } => {
            assert_eq!(class, "MGTRun");
            assert_eq!(bytes.len(), 105);
        }
        other => unreachable!("kept as bytes, not {other:?}"),
    }
}
