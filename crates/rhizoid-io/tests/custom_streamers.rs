//! Classes with hand-written streamers, read by decoders: the built-in ones
//! on the files of scikit-hep-testdata that hold them (in
//! `RHIZOID_CORPUS`; skipped when absent), and one the reader registers.
//! The `KM3NeT` values are what uproot reads with the layouts of `KM3NeT`'s
//! own readers (km3io, KM3io.jl).

use std::path::PathBuf;

use rhizoid_io::columnar::Scalars;
use rhizoid_io::streamer::Streamers;
use rhizoid_io::tree::Tree;
use rhizoid_io::{DynObject, File, ReadOptions, Value};

fn find(name: &str) -> Option<PathBuf> {
    let path = PathBuf::from(std::env::var("RHIZOID_CORPUS").ok()?).join(name);
    path.exists().then_some(path)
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

#[test]
fn km3net_events_and_summary_slices() {
    let Some(path) = find("uproot-issue407.root") else {
        return;
    };
    let file = File::open(path).expect("open");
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
    let file = File::open(path).expect("open");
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

/// Every `KM3NeT` online file of the corpus: no branch of the classes of
/// hand-written streamers is kept undecoded.
#[test]
fn km3net_hits_are_never_kept() {
    for name in [
        "uproot-issue-76.root",
        "uproot-issue124.root",
        "uproot-issue407.root",
        "uproot-issue408.root",
        "uproot-issue431.root",
        "uproot-issue433-splitlevel2.root",
        "uproot-issue433-splitlevel4.root",
        "uproot-issue434.root",
    ] {
        let Some(path) = find(name) else { continue };
        let file = File::open(path).expect("open");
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
                let vs = column
                    .read(..)
                    .unwrap_or_else(|e| unreachable!("{name} {}: {e}", b.unique_name()));
                assert!(
                    !vs.iter().any(has_opaque),
                    "{name} {}: kept undecoded",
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
    let file = File::open(path).expect("open");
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

#[test]
fn roofit_objects() {
    if let Some(path) = find("uproot-issue49.root") {
        let file = File::open(path).expect("open");
        // Its `RooLinkedList`s are read; the binnings they hold, of a
        // version the file does not describe, are kept.
        let fit = file.get_dyn("fitResult").expect("fitResult");
        assert_eq!(fit.class(), "RooFitResult");
    }
    if let Some(path) = find("uproot-issue-350.root") {
        let file = File::open(path).expect("open");
        for key in file.keys().filter(|k| k.class_name() == "RooRealVar") {
            let var = file.get_dyn(key.name()).expect("a RooRealVar");
            assert!(var.get("_error").is_some(), "{var:?}");
            assert!(var.get("_sharedProp").is_some(), "{var:?}");
        }
    }
}

#[test]
fn ttime() {
    if let Some(path) = find("uproot-issue-861.root") {
        let file = File::open(path).expect("open");
        for name in ["RealTime_0", "LiveTime_0"] {
            let t = file.get_dyn(name).expect("a TTime");
            assert_eq!(t.class(), "TTime");
            assert!(int(&t, "fMilliSec") >= 0);
        }
    }
}

/// Collections of a class of a template with a hand-written streamer.
#[test]
fn symmetric_matrices_in_vectors() {
    let Some(path) = find("uproot-issue-1610.root") else {
        return;
    };
    let file = File::open(path).expect("open");
    let tree = file.tree("TMatrixTSymAnalysis").expect("tree");
    for entry in values(&tree, "covMatrixOfTurn") {
        assert!(!has_opaque(&entry), "{entry:?}");
        for m in list(&entry) {
            assert_eq!(object(m).class(), "TMatrixTSym<double>");
        }
    }
}

/// A decoder the reader registers comes before the built-in one, in a
/// tree's branches as in keys.
#[test]
fn registered_decoders_come_first() {
    let Some(path) = find("uproot-issue407.root") else {
        return;
    };
    let streamers = Streamers::new().register("KM3NETDAQ::JDAQPreamble", |r| {
        let length = r.read_i32()?;
        r.skip(4)?;
        Ok(Value::I32(length))
    });
    let file = ReadOptions::new()
        .streamers(streamers)
        .open(path)
        .expect("open");
    let tree = file.tree("KM3NET_EVENT").expect("events");
    let lengths = values(&tree, "KM3NETDAQ::JDAQPreamble");
    assert_eq!(
        lengths,
        [Value::I32(1340), Value::I32(2250), Value::I32(998)]
    );
}

/// Async reads decode with the same decoders.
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

    let Some(path) = find("uproot-issue407.root") else {
        return;
    };
    let bytes = std::fs::read(path).expect("read");
    let file = block_on(ReadOptions::new().open_async(bytes)).expect("open");
    let tree = block_on(file.tree("KM3NET_EVENT")).expect("events");
    let hits =
        block_on(tree.column::<Value>("snapshotHits").expect("hits").read(..)).expect("read");
    assert_eq!(list(&hits[0]).len(), 96);
    assert_eq!(sum(list(&hits[0]), "tdc"), 2_950_429_801);
}
