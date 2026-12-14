//! Classes with hand-written streamers, read by decoders.
//!
//! - `root_custom_streamers.root` (`tests/cross/root_custom_streamers.C`,
//!   ROOT 6.42): built-in decoders of ROOT's classes, the collections that
//!   stream as their bases do, and a split collection with a base of a
//!   streamer of its own and loop members. Expected values are what the
//!   macro wrote, as ROOT reads them back.
//! - Files of scikit-hep-testdata, in `RHIZOID_CORPUS` (or its `streamers`
//!   or `geometries` directory, where `tests/cross/fetch_corpus.py` puts
//!   them); skipped when absent, unless `RHIZOID_CORPUS_REQUIRED` is set. The `KM3NeT`
//!   values are what `tests/cross/uproot_km3net.py` prints: uproot reading
//!   with the layouts of `KM3NeT`'s own readers (km3io, KM3io.jl). The
//!   others are ROOT's (`TTime`, `RooFitResult`), uproot's
//!   (`TMatrixTSym`), or, for STAR's and nEXO's, those of the bytes, as
//!   ROOT 6.42 dumps them and the keys' names say.

use std::path::{Path, PathBuf};

use rhizoid_io::columnar::Scalars;
use rhizoid_io::streamer::Decoders;
use rhizoid_io::tree::Tree;
use rhizoid_io::{
    DynObject, Error, ErrorKind, File, FileWriter, ReadOptions, UpdateOptions, Value, WriteOptions,
};

#[path = "support/corpus.rs"]
mod corpus;

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_custom_streamers.root")
}

/// A file of the corpus, if there; required with `RHIZOID_CORPUS_REQUIRED`.
fn find(name: &str) -> Option<PathBuf> {
    corpus::file(name, &["streamers", "geometries"])
}

/// How a file of the corpus is read: its objects (geometries) as deep as
/// they nest, on threads of rhizoid's own.
fn corpus_options() -> ReadOptions {
    ReadOptions::new().deep_threads(true)
}

fn values(tree: &Tree, name: &str) -> Vec<Value> {
    tree.column::<Value>(name)
        .unwrap_or_else(|e| unreachable!("{name}: {e}"))
        .read(..)
        .unwrap_or_else(|e| unreachable!("{name}: {e}"))
}

fn list(v: &Value) -> &[Value] {
    v.as_list().unwrap_or_else(|| unreachable!("a list: {v:?}"))
}

fn object(v: &Value) -> &DynObject {
    v.as_object()
        .unwrap_or_else(|| unreachable!("an object: {v:?}"))
}

fn int(o: &DynObject, name: &str) -> i64 {
    o.get(name)
        .and_then(Value::as_i64)
        .unwrap_or_else(|| unreachable!("{name} of {o:?}"))
}

fn num(o: &DynObject, name: &str) -> f64 {
    o.f64(name).unwrap_or_else(|e| unreachable!("{name}: {e}"))
}

fn text<'a>(o: &'a DynObject, name: &str) -> &'a str {
    o.str(name).unwrap_or_else(|e| unreachable!("{name}: {e}"))
}

/// The sum of member `name` over `items`.
fn sum(items: &[Value], name: &str) -> i64 {
    items.iter().map(|v| int(object(v), name)).sum()
}

/// Whether anything in `v` was kept undecoded.
fn has_opaque(v: &Value) -> bool {
    match v {
        Value::Opaque { .. } => true,
        Value::List(items) => items.iter().any(has_opaque),
        Value::Object(o) => {
            o.bases()
                .iter()
                .any(|b| has_opaque(&Value::Object(Box::new(b.clone()))))
                || o.members().any(|(_, m)| has_opaque(m))
        }
        _ => false,
    }
}

/// The objects of class `class` in `v`, at any depth.
fn of_class<'v>(v: &'v Value, class: &str, out: &mut Vec<&'v DynObject>) {
    match v {
        Value::List(items) => items.iter().for_each(|i| of_class(i, class, out)),
        Value::Object(o) => {
            if o.class() == class {
                out.push(o);
            }
            o.members().for_each(|(_, m)| of_class(m, class, out));
        }
        _ => {}
    }
}

/// The names of the objects of a collection, in order.
fn names(collection: &DynObject) -> Vec<String> {
    list(collection.get("fObjects").expect("fObjects"))
        .iter()
        .map(|o| text(object(o), "fName").to_owned())
        .collect()
}

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("rhizoid-custom-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir.join(name)
}

/// Options with decoders stay what options were: shared across threads
/// and safe to unwind through.
#[test]
fn options_with_decoders_are_send_sync_and_unwind_safe() {
    fn check<T: Send + Sync + std::panic::UnwindSafe + std::panic::RefUnwindSafe>() {}
    check::<ReadOptions>();
    check::<Decoders>();
}

// ---- ROOT's classes, written by ROOT ------------------------------------

#[test]
fn root_objects_without_descriptions() {
    let file = File::open(fixture(), ReadOptions::new()).expect("open");
    let canvas = file.get_dyn("canvas").expect("canvas");
    assert_eq!(canvas.class(), "TCanvas");
    assert_eq!(text(&canvas, "fTitle"), "a canvas");
    assert_eq!((int(&canvas, "fCw"), int(&canvas, "fCh")), (296, 172));
    assert_eq!(
        object(canvas.get("fCatt").expect("fCatt")).class(),
        "TAttCanvas"
    );

    let time = file.get_dyn("time").expect("time");
    assert_eq!(int(&time, "fMilliSec"), 1234);

    let chain = file.get_dyn("chain").expect("chain");
    let files = object(chain.get("fFiles").expect("fFiles"));
    let elements: Vec<(String, i64)> = list(files.get("fObjects").expect("elements"))
        .iter()
        .map(|e| {
            let e = object(e);
            assert_eq!(e.class(), "TChainElement");
            (text(e, "fTitle").to_owned(), int(e, "fEntries"))
        })
        .collect();
    assert_eq!(
        elements,
        [("first.root".to_owned(), 5), ("second.root".to_owned(), 7)]
    );
    for v in [
        Value::Object(Box::new(canvas)),
        Value::Object(Box::new(chain)),
    ] {
        assert!(!has_opaque(&v));
    }
}

/// `THashTable` and `TOrdCollection` stream as `TCollection` does,
/// `TSortedList` as `TList`; `TBtree` has six numbers first.
#[test]
fn collections_that_stream_as_their_bases() {
    let file = File::open(fixture(), ReadOptions::new()).expect("open");
    for (key, order) in [
        ("hash", ["a", "b"]),
        ("ord", ["b", "a"]),
        ("sorted", ["a", "b"]),
        ("btree", ["a", "b"]),
    ] {
        let c = file.get_dyn(key).expect(key);
        assert_eq!(names(&c), order, "{key}");
    }
    let btree = file.get_dyn("btree").expect("btree");
    let order: Vec<i64> = [
        "fOrder",
        "fOrder2",
        "fInnerLowWaterMark",
        "fLeafLowWaterMark",
        "fInnerMaxIndex",
        "fLeafMaxIndex",
    ]
    .iter()
    .map(|m| int(&btree, m))
    .collect();
    assert_eq!(order, [3, 8, 1, 2, 3, 7]);
}

#[test]
fn roofit_objects() {
    let file = File::open(fixture(), ReadOptions::new()).expect("open");
    let x = file.get_dyn("x").expect("x");
    assert_eq!((num(&x, "_value"), num(&x, "_error")), (1.5, 0.25));
    let binning = object(x.get("_binning").expect("_binning"));
    assert_eq!(binning.class(), "RooUniformBinning");
    assert_eq!((num(binning, "_xlo"), num(binning, "_xhi")), (0.0, 10.0));
    assert_eq!(binning.base("RooAbsBinning").expect("base").version(), 2);
    let linked = file.get_dyn("list").expect("list");
    let items = linked.get("_list").and_then(Value::as_list).expect("_list");
    assert_eq!(items.len(), 1);
    assert_eq!(text(object(&items[0]), "fName"), "x");
    for key in ["x", "list", "w"] {
        let v = file.get::<Value>(key).expect(key);
        assert!(!has_opaque(&v), "{key}");
    }
}

/// Split, a vector of elements with a base of a streamer of its own and
/// loop members, of objects and of pointers: entry `e`, element `k` has
/// base `10 e + k`, hits `100 e + 10 k + i`, pointers to hits
/// `-(100 e + 10 k + i)`; entry 1 is empty.
#[test]
fn split_bases_and_loops() {
    let file = File::open(fixture(), ReadOptions::new()).expect("open");
    let tree = file.tree("t").expect("tree");
    let ids = |v: &Value| -> Vec<Vec<i64>> {
        list(v)
            .iter()
            .map(|items| list(items).iter().map(|h| int(object(h), "fId")).collect())
            .collect()
    };
    let bases: Vec<Vec<i64>> = values(&tree, "v.CsBase")
        .iter()
        .map(|e| list(e).iter().map(|b| int(object(b), "fB")).collect())
        .collect();
    assert_eq!(bases, [vec![0, 1], vec![], vec![20]]);
    let hits: Vec<Vec<Vec<i64>>> = values(&tree, "v.fHits").iter().map(ids).collect();
    assert_eq!(hits, [vec![vec![0, 1], vec![10]], vec![], vec![vec![]]]);
    let pointers: Vec<Vec<Vec<i64>>> = values(&tree, "v.fPtrs").iter().map(ids).collect();
    assert_eq!(
        pointers,
        [vec![vec![0], vec![]], vec![], vec![vec![-200, -201]]]
    );
    // Whole, the base of each element is its branch's.
    let whole = values(&tree, "v");
    let second = object(&list(&whole[0])[1]);
    assert_eq!((int(second, "fB"), int(second, "fN")), (1, 1));
}

/// A class of a streamer of its own, whole in each entry of a branch that
/// is not split (`fType` -1: ROOT calls its streamer): read by a decoder,
/// which the file's description cannot stand for.
#[test]
fn unsplit_branches_of_classes_of_streamers_of_their_own() {
    let decoders = Decoders::new().register("CsBase", |r| Ok(Value::I32(r.read_i32()?)));
    let file = File::open(fixture(), ReadOptions::new().decoders(decoders)).expect("open");
    let tree = file.tree("t").expect("tree");
    assert_eq!(
        values(&tree, "base"),
        [Value::I32(30), Value::I32(31), Value::I32(32)]
    );
    // Without a decoder, read as described (a header, then `fB`), it is
    // not what the streamer wrote.
    let file = File::open(fixture(), ReadOptions::new()).expect("open");
    let tree = file.tree("t").expect("tree");
    let read = tree.column::<Value>("base").and_then(|c| c.read(..));
    assert!(
        read.is_err() || read.is_ok_and(|v| v != [Value::I32(30), Value::I32(31), Value::I32(32)])
    );
}

/// A class of a built-in decoder stored in a branch as its members, without
/// a header, is read as the file describes it: so ROOT wrote it.
#[test]
fn members_of_classes_of_decoders_are_their_description() {
    let file = File::open(fixture(), ReadOptions::new()).expect("open");
    let tree = file.tree("t").expect("tree");
    for branch in ["time0", "fMilliSec"] {
        let got: Vec<i64> = values(&tree, branch)
            .iter()
            .map(|v| match v {
                Value::Object(o) => int(o, "fMilliSec"),
                v => v.as_i64().expect("a number"),
            })
            .collect();
        assert_eq!(got, [1000, 1001, 1002], "{branch}");
    }
}

// ---- Decoders the reader registers --------------------------------------

/// A decoder the reader registers comes before the built-in one; one that
/// declines leaves the object to the next.
#[test]
fn registered_decoders_come_first_and_may_decline() {
    let decoders = Decoders::new().register("TTime", |r| {
        let h = r.read_header()?;
        let ms = r.read_i64()?;
        r.finish(h)?;
        Ok(Value::I64(-ms))
    });
    let file = File::open(fixture(), ReadOptions::new().decoders(decoders)).expect("open");
    assert_eq!(file.get::<Value>("time").expect("time"), Value::I64(-1234));

    let declining = Decoders::new().register("TTime", |_| {
        Err(Error::new(ErrorKind::Unsupported, "not this one"))
    });
    let file = File::open(fixture(), ReadOptions::new().decoders(declining)).expect("open");
    assert_eq!(int(&file.get_dyn("time").expect("time"), "fMilliSec"), 1234);
}

/// Through the async API, with the reader's decoders.
#[cfg(feature = "async")]
#[test]
fn async_reads_use_the_decoders() {
    use std::pin::pin;
    use std::sync::Arc;
    use std::task::{Context, Poll, Wake, Waker};

    struct Unpark(std::thread::Thread);
    impl Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    fn block_on<F: Future>(f: F) -> F::Output {
        let mut f = pin!(f);
        let waker = Waker::from(Arc::new(Unpark(std::thread::current())));
        let mut cx = Context::from_waker(&waker);
        loop {
            if let Poll::Ready(v) = f.as_mut().poll(&mut cx) {
                return v;
            }
            std::thread::park();
        }
    }

    let decoders = Decoders::new().register("CsHit", |r| {
        let h = r.read_header()?;
        r.skip_to_end(h)?;
        Ok(Value::I32(7))
    });
    let bytes = std::fs::read(fixture()).expect("read");
    let file = block_on(File::open_async(
        bytes,
        ReadOptions::new().decoders(decoders),
    ))
    .expect("open");
    let time = block_on(file.get_dyn("time")).expect("time");
    assert_eq!(int(&time, "fMilliSec"), 1234);
    let tree = block_on(file.tree("t")).expect("tree");
    let hits = block_on(tree.column::<Value>("v.fHits").expect("hits").read(..)).expect("read");
    assert_eq!(list(&list(&hits[0])[0]), [Value::I32(7), Value::I32(7)]);
}

// ---- Writing ----------------------------------------------------------------

/// Hand-built objects of a built-in decoder's class: what they are refused
/// with.
const NO_ENCODER: &str = "hand-written streamer rhizoid has no encoder for";

/// The `Unsupported` error writing `o` meets, which says `needle`.
fn refused(name: &str, o: &DynObject, needle: &str) {
    // A file of each: tests run at once.
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let w =
        FileWriter::create(temp(&format!("refused{n}.root")), WriteOptions::new()).expect("create");
    let e = w.put(name, o).expect_err(name);
    w.abort().expect("abort");
    assert_eq!(e.kind(), ErrorKind::Unsupported, "{name}: {e}");
    assert!(e.to_string().contains(needle), "{name}: {e}");
}

/// Objects decoders read, and those holding them, are not written; their
/// keys are copied whole.
#[test]
fn decoded_objects_are_copied_not_written() {
    let file = File::open(fixture(), ReadOptions::new()).expect("open");
    for key in ["time", "chain", "canvas", "btree", "list", "x"] {
        let o = file.get_dyn(key).expect(key);
        let w = FileWriter::create(temp(&format!("refused-{key}.root")), WriteOptions::new())
            .expect("open");
        let e = w.put(key, &o).expect_err(key);
        w.abort().expect("abort");
        assert_eq!(e.kind(), ErrorKind::Unsupported, "{key}");
        assert!(e.to_string().contains("copy_from"), "{key}: {e}");
    }
    // A `TChainElement` inside a list.
    let chain = file.get_dyn("chain").expect("chain");
    let elements = object(chain.get("fFiles").expect("fFiles"))
        .get("fObjects")
        .and_then(Value::as_list)
        .expect("elements")
        .to_vec();
    let list = DynObject::new("TList")
        .with("fName", "")
        .with("fObjects", Value::List(elements));
    refused("elements", &list, "copy_from");
    // Built anew, of a class a built-in decoder reads.
    refused(
        "time",
        &DynObject::new("TTime").with("fMilliSec", 1_i64),
        NO_ENCODER,
    );
    refused(
        "canvas",
        &DynObject::new("TCanvas").with("fCw", 1_u32),
        NO_ENCODER,
    );

    // Copied, they read the same.
    let path = temp("copied.root");
    // `list` too, not read back by ROOT here: its items are `RooAbsArg`s,
    // which ROOT reads only within a workspace or a dataset.
    let keys = ["time", "chain", "canvas", "btree", "x", "list"];
    let w = FileWriter::create(&path, WriteOptions::new()).expect("copy");
    keys.iter()
        .try_for_each(|k| w.copy_from(&file, k))
        .expect("copy");
    w.finish().expect("copy");
    let again = File::open(&path, ReadOptions::new()).expect("reopen");
    for key in keys {
        assert_eq!(
            again.get_dyn(key).expect(key),
            file.get_dyn(key).expect(key),
            "{key}"
        );
    }
    if let Ok(root) = std::env::var("RHIZOID_ROOT") {
        let run = std::process::Command::new(root)
            .args(["-b", "-q", "-l", "-e"])
            .arg(format!(
                "TFile f(\"{}\"); auto t = f.Get<TTime>(\"time\"); \
                 auto c = f.Get<TChain>(\"chain\"); auto v = f.Get<TCanvas>(\"canvas\"); \
                 auto b = f.Get<TBtree>(\"btree\"); auto x = f.Get<RooRealVar>(\"x\"); \
                 printf(\"time %lld files %d ww %u btree %d x %g;\", (Long64_t)*t, \
                 c->GetListOfFiles()->GetEntries(), v->GetWw(), b->GetSize(), x->getVal());",
                path.display()
            ))
            .output()
            .expect("run root");
        let stdout = String::from_utf8_lossy(&run.stdout);
        assert!(
            stdout.contains("time 1234 files 2 ww 296 btree 2 x 1.5;"),
            "{stdout}"
        );
    }
}

/// Values with canonical ids: ids count the objects read before them, and
/// a tree with a branch added, or merged, has more. Values holding
/// references compare equal so too, the references renumbered with the
/// objects they name.
fn without_ids(values: &[Value]) -> Vec<Value> {
    values.iter().map(Value::with_canonical_ids).collect()
}

/// A tree whose user information holds an object of a built-in decoder's
/// class (a `TChainElement`) is merged, and branches are added to it: its
/// object is read to be written again without decoders, that object kept
/// as it was. (`IfExists::Extend` writes a tree object of its own, without
/// the user information, as it always did.)
#[cfg(feature = "derive")]
#[test]
fn trees_holding_decoded_objects_are_merged_and_added_to() {
    #[derive(rhizoid_io::Root)]
    struct Added {
        m: i32,
    }
    let info = |file: &File| {
        let tree = file.get_dyn("info").expect("info");
        let user = object(tree.get("fUserInfo").expect("fUserInfo"));
        let items = list(user.get("fObjects").expect("items")).to_vec();
        (tree.f64("fEntries").expect("entries"), items)
    };
    let source = File::open(fixture(), ReadOptions::new()).expect("open");
    let (_, items) = info(&source);
    assert_eq!(object(&items[0]).class(), "TChainElement");

    let merged = temp("merged.root");
    rhizoid_io::merge(
        [fixture(), fixture()],
        &merged,
        rhizoid_io::MergeOptions::new(),
    )
    .expect("merge");
    let (entries, again) = info(&File::open(&merged, ReadOptions::new()).expect("merged"));
    assert_eq!((entries, without_ids(&again)), (6.0, without_ids(&items)));

    let added = temp("added.root");
    std::fs::copy(fixture(), &added).expect("copy");
    let f = FileWriter::update(&added, UpdateOptions::new()).expect("add a branch");
    let options = rhizoid_io::tree::TreeOptions::new().if_exists(rhizoid_io::IfExists::AddBranches);
    let mut t = f.tree::<Added>("info", options).expect("add a branch");
    for m in 0..3 {
        t.fill(Added { m }).expect("add a branch");
    }
    t.finish().expect("add a branch");
    f.finish().expect("add a branch");
    let file = File::open(&added, ReadOptions::new()).expect("added");
    let (entries, again) = info(&file);
    assert_eq!((entries, without_ids(&again)), (3.0, without_ids(&items)));
    let m = file
        .tree("info")
        .expect("info")
        .column::<i32>("m")
        .expect("m")
        .read(..);
    assert_eq!(m.expect("read"), [0, 1, 2]);
}

/// A pad, described, with a `TQObject` base of no bytes that no decoder
/// reads: written, edited or not.
#[test]
fn pads_are_written_edited() {
    let file = File::open(fixture(), ReadOptions::new()).expect("open");
    let mut pad = file.get_dyn("pad").expect("pad");
    assert!(pad.base("TQObject").is_some());
    pad.set("fTitle", "an edited pad");
    let path = temp("pad.root");
    let w = FileWriter::create(&path, WriteOptions::new()).expect("write");
    w.put("pad", &pad).expect("write");
    w.finish().expect("write");
    let again = File::open(&path, ReadOptions::new()).expect("reopen");
    let back = again.get_dyn("pad").expect("pad");
    assert_eq!(text(&back, "fTitle"), "an edited pad");
    assert_eq!(back, pad);
    if let Ok(root) = std::env::var("RHIZOID_ROOT") {
        let run = std::process::Command::new(root)
            .args(["-b", "-q", "-l", "-e"])
            .arg(format!(
                "TFile f(\"{}\"); auto p = f.Get<TPad>(\"pad\"); \
                 printf(\"title %s;\", p->GetTitle());",
                path.display()
            ))
            .output()
            .expect("run root");
        let stdout = String::from_utf8_lossy(&run.stdout);
        assert!(stdout.contains("title an edited pad;"), "{stdout}");
    }
}

/// An object a decoder the reader registered read is not written either.
#[test]
fn objects_of_registered_decoders_are_not_written() {
    let decoders = Decoders::new().register("TTime", |r| {
        let h = r.read_header()?;
        let o = DynObject::new("TTime").with("ms", r.read_i64()?);
        r.finish(h)?;
        Ok(Value::Object(Box::new(o)))
    });
    let file = File::open(fixture(), ReadOptions::new().decoders(decoders)).expect("open");
    refused("time", &file.get_dyn("time").expect("time"), "copy_from");
    // Read from a tree too.
    let decoders = Decoders::new().register("CsHit", |r| {
        let h = r.read_header()?;
        r.skip_to_end(h)?;
        Ok(Value::Object(Box::new(DynObject::new("CsHit"))))
    });
    let file = File::open(fixture(), ReadOptions::new().decoders(decoders)).expect("open");
    let tree = file.tree("t").expect("tree");
    let hits = values(&tree, "v.fHits");
    refused(
        "from a tree",
        object(&list(&list(&hits[0])[0])[0]),
        "copy_from",
    );
}

// ---- KM3NeT -------------------------------------------------------------------

#[test]
fn km3net_events_and_summary_slices() {
    let Some(path) = find("uproot-issue407.root") else {
        return;
    };
    let file = File::open(path, corpus_options()).expect("open");
    let events = file.tree("KM3NET_EVENT").expect("events");
    // Per event: hits, and the sums of their `id`, `tdc`, `tot`, `pmt`.
    let snapshot = [
        (96, 77_627_100_295, 2_950_429_801, 2344, 1398),
        (124, 100_288_225_564, 7_282_415_137, 3453, 2031),
        (78, 63_079_311_612, 4_953_933_121, 1930, 1084),
    ];
    for (e, hits) in values(&events, "snapshotHits").iter().enumerate() {
        let hits = list(hits);
        let (n, id, tdc, tot, pmt) = snapshot[e];
        assert_eq!(hits.len(), n, "event {e}");
        assert_eq!(sum(hits, "id"), id);
        assert_eq!(sum(hits, "tdc"), tdc);
        assert_eq!(sum(hits, "tot"), tot);
        assert_eq!(sum(hits, "pmt"), pmt);
    }
    let triggered = [
        (18, 553_198_783, 312),
        (53, 3_112_652_868, 986),
        (9, 571_604_005, 36),
    ];
    for (e, hits) in values(&events, "triggeredHits").iter().enumerate() {
        let hits = list(hits);
        let (n, tdc, mask) = triggered[e];
        assert_eq!(hits.len(), n, "event {e}");
        assert_eq!(sum(hits, "tdc"), tdc);
        assert_eq!(sum(hits, "trigger_mask"), mask);
    }
    let preambles = values(&events, "KM3NETDAQ::JDAQPreamble");
    let lengths: Vec<i64> = preambles.iter().map(|p| int(object(p), "length")).collect();
    assert_eq!(lengths, [1340, 2250, 998]);
    assert!(preambles.iter().all(|p| int(object(p), "type") == 10001));

    let slices = file.tree("KM3NET_SUMMARYSLICE").expect("summary slices");
    let expected = [
        (64, 51_753_103_624, 141_744),
        (66, 53_371_050_573, 146_185),
        (68, 54_988_982_322, 149_365),
    ];
    for (e, frames) in values(&slices, "vector<KM3NETDAQ::JDAQSummaryFrame>")
        .iter()
        .enumerate()
    {
        let frames = list(frames);
        let (n, id, rates) = expected[e];
        assert_eq!(frames.len(), n, "slice {e}");
        assert_eq!(sum(frames, "id"), id);
        let total: i64 = frames
            .iter()
            .map(|f| match object(f).get("rates").and_then(Value::as_array) {
                Some(Scalars::U8(rates)) => rates.iter().map(|&r| i64::from(r)).sum::<i64>(),
                other => unreachable!("rates: {other:?}"),
            })
            .sum();
        assert_eq!(total, rates);
    }
}

/// The hits of every frame of a timeslice entry.
fn timeslice_hits(entry: &Value) -> Vec<Value> {
    list(entry)
        .iter()
        .flat_map(|frame| {
            let frame = object(frame);
            list(frame.get("buffer").expect("buffer")).to_vec()
        })
        .collect()
}

#[test]
fn km3net_timeslices() {
    let Some(path) = find("uproot-issue407.root") else {
        return;
    };
    let file = File::open(path, corpus_options()).expect("open");
    // Unsplit: the frames streamed member by member.
    let tree = file.tree("KM3NET_TIMESLICE").expect("timeslices");
    let expected = [
        (48_550, 78_996_899_945, 1_256_246),
        (57_425, 265_148_708_280, 1_441_254),
        (47_717, 130_389_991_802, 1_214_182),
    ];
    for (e, entry) in values(&tree, "vector<KM3NETDAQ::JDAQSuperFrame>")
        .iter()
        .enumerate()
    {
        let hits = timeslice_hits(entry);
        let (n, tdc, tot) = expected[e];
        assert_eq!(hits.len(), n, "entry {e}");
        assert_eq!(sum(&hits, "tdc"), tdc);
        assert_eq!(sum(&hits, "tot"), tot);
    }
    // Split: the hits of all frames of an entry behind one header.
    let tree = file.tree("KM3NET_TIMESLICE_L1").expect("L1");
    let expected = [
        (49_243, 2_427_680_605_008),
        (49_054, 2_435_560_207_110),
        (49_166, 2_454_994_194_255),
    ];
    for (e, frames) in values(&tree, "vector<KM3NETDAQ::JDAQSuperFrame>.buffer")
        .iter()
        .enumerate()
    {
        let hits: Vec<Value> = list(frames).iter().flat_map(|f| list(f).to_vec()).collect();
        assert_eq!((hits.len(), sum(&hits, "tdc")), expected[e], "entry {e}");
    }
    // A base of the frames, split: its members, frame after frame.
    let preambles = values(
        &tree,
        "vector<KM3NETDAQ::JDAQSuperFrame>.KM3NETDAQ::JDAQPreamble",
    );
    let first = list(&preambles[0]);
    assert_eq!(first.len(), 69);
    assert_eq!(int(object(&first[0]), "length"), 0x1748);
    assert_eq!(int(object(&first[1]), "length"), 0x17c0);
    assert!(first.iter().all(|p| int(object(p), "type") == 0x65));
}

/// The `KM3NeT` online files: no branch of the classes of hand-written
/// streamers is kept undecoded, split or not.
#[test]
fn km3net_hits_are_never_kept() {
    let paths = ["uproot-issue407.root", "uproot-issue433-splitlevel2.root"]
        .iter()
        .filter_map(|n| find(n));
    for path in paths {
        let file = File::open(&path, ReadOptions::new()).expect("open");
        for tree in [
            "KM3NET_EVENT",
            "KM3NET_SUMMARYSLICE",
            "KM3NET_TIMESLICE",
            "KM3NET_TIMESLICE_L0",
            "KM3NET_TIMESLICE_L1",
            "KM3NET_TIMESLICE_L2",
            "KM3NET_TIMESLICE_SN",
        ] {
            let Ok(tree) = file.tree(tree) else { continue };
            for b in tree.readable_branches() {
                let Ok(column) = tree.column::<Value>(b.unique_name()) else {
                    continue;
                };
                let vs = column.read(..).unwrap_or_else(|e| {
                    unreachable!("{} {}: {e}", path.display(), b.unique_name())
                });
                assert!(
                    !vs.iter().any(has_opaque),
                    "{} {}: kept undecoded",
                    path.display(),
                    b.unique_name()
                );
            }
        }
    }
}

#[test]
fn km3net_frames_streamed_member_by_member_have_one_loop_header() {
    let Some(path) = find("uproot-issue433-splitlevel2.root") else {
        return;
    };
    let file = File::open(path, corpus_options()).expect("open");
    let tree = file.tree("KM3NET_TIMESLICE_L0").expect("L0");
    let expected = [
        (10, 486_236_336),
        (3714, 83_309_948_732),
        (8411, 164_531_510_037),
    ];
    for (e, entry) in values(&tree, "vector<KM3NETDAQ::JDAQSuperFrame>")
        .iter()
        .enumerate()
    {
        let hits = timeslice_hits(entry);
        assert_eq!((hits.len(), sum(&hits, "tdc")), expected[e], "entry {e}");
    }
}

// ---- Others of the corpus -------------------------------------------------

/// Values as ROOT 6.42 reads them (`RooFitResult::status`, `minNll`,
/// `edm`, `floatParsFinal`).
#[test]
fn a_fit_result_holding_linked_lists() {
    let Some(path) = find("uproot-issue49.root") else {
        return;
    };
    let file = File::open(path, corpus_options()).expect("open");
    let fit = file.get_dyn("fitResult").expect("fitResult");
    assert_eq!(fit.class(), "RooFitResult");
    assert_eq!(int(&fit, "_status"), 0);
    assert_eq!(num(&fit, "_minNLL"), 36.353_584_672_383_77);
    assert_eq!(num(&fit, "_edm"), 0.000_121_318_149_857_442_16);
    let pars = object(fit.get("_finalPars").expect("_finalPars"));
    let linked = object(pars.get("_list").expect("_list"));
    let pars = list(linked.get("_list").expect("items"));
    assert_eq!(pars.len(), 70);
    let first = object(&pars[0]);
    assert_eq!(text(first, "fName"), "ATLAS_BR_yy");
    assert_eq!(num(first, "_value"), -0.002_065_766_162_013_815_7);
}

/// The `RooRealVar`s of a `RooPlot` (which ROOT 6.42 fails to read back).
#[test]
fn real_vars_in_a_plot() {
    let Some(path) = find("uproot-issue-350.root") else {
        return;
    };
    let file = File::open(path, corpus_options()).expect("open");
    let plot = file
        .get::<Value>("frame_obs_x_singlechannel_55ec53337000")
        .expect("plot");
    let mut vars = Vec::new();
    of_class(&plot, "RooRealVar", &mut vars);
    assert_ne!(vars.len(), 0);
    for var in vars {
        assert!(var.get("_error").is_some() && var.get("_sharedProp").is_some());
    }
}

/// Values as ROOT 6.42 reads them.
#[test]
fn ttime() {
    let Some(path) = find("uproot-issue-861.root") else {
        return;
    };
    let file = File::open(path, corpus_options()).expect("open");
    for (name, ms) in [("RealTime_0", 66_222_404), ("LiveTime_0", 66_125_790)] {
        let t = file.get_dyn(name).expect("a TTime");
        assert_eq!(t.class(), "TTime");
        assert_eq!(int(&t, "fMilliSec"), ms, "{name}");
    }
}

/// `CoMPASS`'s calibration, which the file does not describe: its bytes, as
/// the file holds them (`streamer/known.rs`).
#[test]
fn compass_calibration() {
    let Some(path) = find("uproot-issue-861.root") else {
        return;
    };
    let file = File::open(path, corpus_options()).expect("open");
    let c = file.get_dyn("Energy/Calibration_0").expect("a calibration");
    assert_eq!((c.class(), c.version()), ("CalibrationCoefficient", 5));
    let coefficients = c
        .get("coefficients")
        .and_then(Value::as_array)
        .expect("coefficients")
        .to_f64_vec();
    assert_eq!(coefficients, [0.66093, 0.17152, 3.6e-8]);
    assert_eq!(text(&c, "unit"), "keV");
    assert!(file.diagnostics().is_empty(), "{:?}", file.diagnostics());
}

/// MGDO's events, as LEGEND's reader reads them (`LegendUpROOTIO.jl`): each
/// event's energy is its channels', and its digitizer's time stamp the
/// whole seconds of its time; the samples are those of the bytes. The run,
/// which the file does not describe, stays bytes.
#[test]
fn mgdo_events() {
    let Some(path) = find("uproot-issue-607.root") else {
        return;
    };
    let file = File::open(path, corpus_options()).expect("open");
    let tree = file.tree("MGTree").expect("tree");
    let events = values(&tree, "event");
    assert_eq!(events.len(), 11);
    let mut channels = 0;
    for event in &events {
        assert!(!has_opaque(event), "{event:?}");
        let e = object(event);
        assert_eq!((e.class(), e.version()), ("MGTEvent", 9));
        let items = |name: &str| {
            let clones = object(e.get(name).expect(name));
            assert_eq!(clones.class(), "MGTClonesArray");
            assert_eq!(int(clones, "tail"), 1);
            list(clones.get("fObjects").expect("fObjects")).to_vec()
        };
        let digitizers = items("fDigitizerData");
        let waveforms = items("fWaveforms");
        let aux = items("fAuxWaveforms");
        assert_eq!(digitizers.len(), waveforms.len());
        assert_eq!(aux.len(), waveforms.len());
        channels += waveforms.len();
        // The map of active channels says which the digitizers are.
        let active = e.get("fActiveID").and_then(Value::as_array);
        let active = active.expect("fActiveID").to_f64_vec();
        assert_eq!(active.len(), 24);
        let on = (0_i64..).zip(&active).filter(|(_, on)| **on != 0.0);
        let on: Vec<i64> = on.map(|(i, _)| i).collect();
        let ids: Vec<i64> = digitizers.iter().map(|d| int(object(d), "fID")).collect();
        assert_eq!(on, ids);
        let energy: f64 = digitizers.iter().map(|d| num(object(d), "fEnergy")).sum();
        assert!((energy - num(e, "fETotal")).abs() < 1e-6, "{energy}");
        for ((d, w), a) in digitizers.iter().zip(&waveforms).zip(&aux) {
            let (d, w, a) = (object(d), object(w), object(a));
            assert_eq!(d.class(), "GETGERDADigitizerData");
            assert_eq!(num(d, "fTimeStamp"), num(e, "fTime").floor());
            assert_eq!(int(w, "fID"), int(d, "fID"));
            assert_eq!(int(a, "fID"), int(d, "fID"));
            for (wf, rate, n) in [(w, 0.025, 4096), (a, 0.1, 1000)] {
                assert_eq!(wf.class(), "MGTWaveform");
                assert_eq!(num(wf, "fSampFreq"), rate);
                assert_eq!(int(wf, "fWFEncScheme"), 3);
                let data = wf.get("fData").and_then(Value::as_array).expect("fData");
                assert_eq!(data.len(), n);
            }
        }
    }
    assert_eq!(channels, 18);
    let first = object(&events[0]);
    assert_eq!(num(first, "fETotal"), 86.983_589_666_769_25);
    assert_eq!(num(first, "fTime"), 1_440_608_785.364_249);
    let waveforms = object(first.get("fWaveforms").expect("fWaveforms"));
    let wf = object(&list(waveforms.get("fObjects").expect("fObjects"))[0]);
    let data = wf.get("fData").and_then(Value::as_array).expect("fData");
    assert_eq!(data.to_f64_vec()[..3], [57658.0, 57763.0, 57734.0]);
    assert!(file.diagnostics().is_empty(), "{:?}", file.diagnostics());
    match file.get::<Value>("run").expect("kept") {
        Value::Opaque { class, .. } => assert_eq!(class, "MGTRun"),
        other => unreachable!("kept as bytes, not {other:?}"),
    }
}

/// Collections of a class of a template with a hand-written streamer; the
/// first row of the first matrix, as uproot reads it.
#[test]
fn symmetric_matrices_in_vectors() {
    let Some(path) = find("uproot-issue-1610.root") else {
        return;
    };
    let file = File::open(path, corpus_options()).expect("open");
    let tree = file.tree("TMatrixTSymAnalysis").expect("tree");
    let entries = values(&tree, "covMatrixOfTurn");
    for entry in &entries {
        assert!(!has_opaque(entry), "{entry:?}");
        for m in list(entry) {
            assert_eq!(object(m).class(), "TMatrixTSym<double>");
        }
    }
    let first = object(&list(&entries[0])[0]);
    let elements = first
        .get("fElements")
        .and_then(Value::as_array)
        .expect("fElements")
        .to_f64_vec();
    let row = [
        3.421_351_148_343_585,
        0.121_231_250_811_786_41,
        -0.144_869_344_915_029_79,
        -0.567_275_841_547_157_7,
        0.000_389_101_965_576_965_43,
        0.044_214_573_767_033_92,
    ];
    assert_eq!(elements.len(), 36);
    assert_eq!(elements[..6], row);
    // Symmetric: the first column is the first row.
    let column: Vec<f64> = (0..6).map(|i| elements[6 * i]).collect();
    assert_eq!(column, row);
}

/// STAR's `StIOEvent`s: the event of a branch, a list holding the event's
/// header (`StEvtHddr`, which the file describes) and STAR's tables, and
/// the tree of branches (rootcint's streamers of `StTree` and `StBranch`).
/// The header holds the run and event of its key's name
/// (`<branch>.<run>.<event>`). The unique IDs are what STAR's
/// `StIO::Write` sets, its key's `StUKey::GetSum`. Every byte is read: no
/// diagnostic, each object ends where its byte count says.
#[test]
fn star_io_events() {
    let Some(path) = find("uproot-issue-418.root") else {
        return;
    };
    let file = File::open(path, corpus_options()).expect("open");
    let event = file
        .get_dyn("geantBranch.0000000123.0000000322")
        .expect("an StIOEvent");
    assert_eq!((event.class(), event.version()), ("StIOEvent", 1));
    assert_eq!(int(&event, "fUniqueID"), 313);
    let held = object(event.get("fObj").expect("fObj"));
    assert_eq!(held.class(), "TList");
    let items = list(held.get("fObjects").expect("fObjects"));
    assert_eq!(items.len(), 17);
    let header = object(&items[0]);
    assert_eq!(header.class(), "StEvtHddr");
    assert_eq!(text(header, "fName"), "RunEvent");
    assert_eq!(int(header, "mRunNumber"), 123);
    assert_eq!(int(header, "mEventNumber"), 322);
    assert_eq!(text(header, "mEventType"), "pythia.");
    assert!(!has_opaque(event.get("fObj").expect("fObj")));

    // The tree of branches: rootcint's streamers of `StTree` and
    // `StBranch`.
    let tree = file.get_dyn("bfcTree.0000002000").expect("an StIOEvent");
    assert_eq!((tree.class(), tree.version()), ("StIOEvent", 1));
    assert_eq!(int(&tree, "fUniqueID"), 2000);
    let st_tree = object(tree.get("fObj").expect("fObj"));
    assert_eq!((st_tree.class(), st_tree.version()), ("StTree", 1));
    assert_eq!(text(st_tree, "fName"), "bfcTree");
    assert_eq!(int(st_tree, "fNEvents"), 2);
    assert_eq!(text(st_tree, "fBaseName"), "output");
    let branches = object(st_tree.get("fList").expect("fList"));
    let got: Vec<(&str, &str, i64, &str, &str)> = list(branches.get("fObjects").expect("items"))
        .iter()
        .map(|b| {
            let b = object(b);
            assert_eq!(b.class(), "StBranch");
            (
                text(b, "fName"),
                text(b, "fTitle"),
                int(b, "fNEvents"),
                text(b, "fFile"),
                text(b, "fOption"),
            )
        })
        .collect();
    assert_eq!(
        got,
        [
            ("eventBranch", ".StBranch", 1, ".none output.event.root", ""),
            (
                "histBranch",
                ".StBranch",
                1,
                ".none output.hist.root",
                "CONST"
            ),
            (
                "runcoBranch",
                ".StBranch",
                1,
                ".none output.runco.root",
                "CONST"
            ),
            ("geantBranch", ".StBranch", 1, "output.geant.root", ""),
        ]
    );
    assert!(file.diagnostics().is_empty(), "{:?}", file.diagnostics());
}

/// STAR's tables (`St_<struct>`, ROOT 5's `TTable`s) of the event, which
/// ROOT reads only with STAR's library: each has as many rows as its
/// `fMaxIndex` says, each of its descriptor's columns. The descriptors are
/// whole: each column lies in the row of `fSize` bytes, after the one
/// before, and holds its values (`fSize` is `fTypeSize` times the
/// dimensions). Tables of one class share the first one's descriptor.
/// Values agree across tables: the event's number is the header's; the
/// first vertex's daughters are the generator's final-state tracks; the
/// hits refer to tracks there are.
#[test]
fn star_tables() {
    let Some(path) = find("uproot-issue-418.root") else {
        return;
    };
    let file = File::open(path, corpus_options()).expect("open");
    let event = file
        .get_dyn("geantBranch.0000000123.0000000322")
        .expect("an StIOEvent");
    let held = object(event.get("fObj").expect("fObj"));
    let items = list(held.get("fObjects").expect("fObjects"));
    let tables: Vec<&DynObject> = items[1..].iter().map(object).collect();
    let got: Vec<(&str, &str, usize)> = tables
        .iter()
        .map(|t| (t.class(), text(t, "fName"), rows(t).len()))
        .collect();
    let expected = [
        ("St_g2t_event", "g2t_event", 1),
        ("St_particle", "particle", 153),
        ("St_g2t_vertex", "g2t_vertex", 55),
        ("St_g2t_track", "g2t_track", 169),
        ("St_g2t_pythia", "g2t_pythia", 1),
        ("St_g2t_tpc_hit", "g2t_tpc_hit", 2597),
        ("St_g2t_ctf_hit", "g2t_tfr_hit", 58),
        ("St_g2t_emc_hit", "g2t_emc_hit", 118),
        ("St_g2t_emc_hit", "g2t_smd_hit", 23),
        ("St_g2t_emc_hit", "g2t_eem_hit", 220),
        ("St_g2t_emc_hit", "g2t_esm_hit", 145),
        ("St_g2t_vpd_hit", "g2t_vpd_hit", 29),
        ("St_g2t_emc_hit", "g2t_zdc_hit", 149),
        ("St_g2t_ctf_hit", "g2t_bbc_hit", 35),
        ("St_g2t_emc_hit", "g2t_fpd_hit", 868),
        ("St_dst_bfc_status", "BfcStatus", 67),
    ];
    assert_eq!(got, expected);
    let mut descriptors: Vec<(&str, &DynObject)> = Vec::new();
    for t in &tables {
        assert_eq!(t.version(), 4, "{}", t.class());
        let filled = int(t, "fMaxIndex");
        assert_eq!(usize::try_from(filled).ok(), Some(rows(t).len()));
        assert!(filled <= int(t, "fN"), "{}", t.class());
        let descriptor = match t.get("descriptor").expect("a descriptor") {
            Value::Object(d) => {
                descriptors.push((t.class(), d));
                &**d
            }
            Value::Ref(to) => {
                let (_, d) = descriptors
                    .iter()
                    .find(|(class, d)| *class == t.class() && d.id() == Some(to.id()))
                    .expect("the descriptor of the first table of the class");
                d
            }
            other => unreachable!("{other:?}"),
        };
        assert_eq!(int(descriptor, "fSize"), 64);
        let names = column_names(descriptor, int(t, "fSize"), t.class());
        for r in rows(t) {
            let r = object(r);
            assert_eq!(r.class(), text(descriptor, "fName"));
            let members: Vec<&str> = r.members().map(|(n, _)| n).collect();
            assert_eq!(members, names, "{}", t.class());
        }
    }
    assert_eq!(descriptors.len(), 10);
    let first = |t: &DynObject| object(&rows(t)[0]).clone();
    let g2t_event = first(tables[0]);
    assert_eq!(int(&g2t_event, "n_event"), 322);
    assert_eq!(int(&g2t_event, "n_track_eg_fs"), 73);
    assert_eq!(int(&first(tables[2]), "n_daughter"), 73);
    assert_eq!(
        int(&first(tables[4]), "subprocess_id"),
        int(&g2t_event, "subprocess_id")
    );
    assert_eq!(int(&first(tables[1]), "idhep"), 2212);
    let tracks = i64::try_from(rows(tables[3]).len()).expect("tracks");
    for hits in &tables[5..15] {
        for hit in rows(hits) {
            let track = int(object(hit), "track_p");
            assert!((1..=tracks).contains(&track), "{track}");
        }
    }
    assert_eq!(chars(&first(tables[15]), "maker_name"), "geant");
}

/// The names of the columns of a table's descriptor, each checked: its
/// type's size, its values, and its place in rows of `row_bytes`.
fn column_names(descriptor: &DynObject, row_bytes: i64, class: &str) -> Vec<String> {
    let t = class;
    let mut end = 0;
    let mut names = Vec::new();
    for c in rows(descriptor) {
        let c = object(c);
        let (at, size, type_size) = (int(c, "fOffset"), int(c, "fSize"), int(c, "fTypeSize"));
        let dims = c
            .get("fIndexArray")
            .and_then(Value::as_array)
            .expect("dims");
        let values: i64 = (0..usize::try_from(int(c, "fDimensions")).expect("dimensions"))
            .map(|i| dims.get(i).and_then(|v| v.as_i64()).expect("a size"))
            .product();
        assert_eq!(size, type_size * values, "{t}");
        let sizes: &[i64] = match int(c, "fType") {
            1 | 2 | 6 => &[4],
            3 | 7 => &[4, 8],
            4 => &[2],
            5 => &[8],
            9 | 10 | 12 => &[1],
            other => unreachable!("type {other}"),
        };
        assert!(sizes.contains(&type_size), "{t}");
        assert!(at >= end && at + size <= row_bytes, "{t}");
        end = at + size;
        names.push(chars(c, "fColumnName"));
    }
    names
}

/// The rows of a table (`fTable`).
fn rows(t: &DynObject) -> &[Value] {
    t.get("fTable").and_then(Value::as_list).expect("rows")
}

/// A `char` array member, as the C string it holds.
fn chars(o: &DynObject, name: &str) -> String {
    let a = o.get(name).and_then(Value::as_array).expect(name);
    let bytes: Vec<u8> = (0..a.len())
        .map(|i| u8::try_from(a.get(i).and_then(|v| v.as_i64()).expect("a char")).expect("a byte"))
        .take_while(|&b| b != 0)
        .collect();
    String::from_utf8(bytes).expect("ASCII")
}

/// nEXO's `SmartRef`s, 20 bytes each as JUNO's `SmartRef::Streamer`
/// writes them (a `TObject`, the process ID's index, the entry): as the
/// member of the headers of each event, and behind the pointers of the
/// event navigator. Each refers to the entry of the same event; the
/// values are those of the baskets' bytes, as ROOT 6.42 dumps them (ROOT,
/// without nEXO's library, reads 18 bytes of each and misreads them).
#[test]
fn nexo_smart_refs() {
    let Some(path) = find("uproot-issue475.root") else {
        return;
    };
    let file = File::open(path, corpus_options()).expect("open");
    let fields = |o: &DynObject| {
        assert_eq!((o.class(), o.version()), ("nEXO::SmartRef", 2));
        (int(o, "fUniqueID"), int(o, "fPID"), int(o, "m_entry"))
    };
    for (tree, first_id) in [("Event/Sim/SimHeader", 2), ("Event/Elec/ElecHeader", 4)] {
        let tree = file.tree(tree).expect("tree");
        let refs = values(&tree, "m_event");
        assert_eq!(refs.len(), 10);
        for (e, r) in (0_i64..).zip(&refs) {
            assert_eq!(fields(object(r)), (first_id + 4 * e, 0, e), "entry {e}");
        }
        for header in values(&tree, tree.branches()[0].name()) {
            assert!(!has_opaque(&header), "{header:?}");
        }
    }
    let navigator = file.tree("Meta/navigator").expect("navigator");
    for (e, refs) in (0_i64..).zip(&values(&navigator, "m_refs")) {
        let refs = list(refs);
        assert_eq!(refs.len(), 2);
        assert_eq!(fields(object(&refs[0])), (1 + 4 * e, 0, e), "entry {e}");
        assert_eq!(fields(object(&refs[1])), (3 + 4 * e, 0, e), "entry {e}");
    }
    assert!(file.diagnostics().is_empty(), "{:?}", file.diagnostics());
}
