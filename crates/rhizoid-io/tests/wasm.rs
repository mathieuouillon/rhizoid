//! WASM (`wasm32-unknown-unknown`): the fixtures decode to exactly what they
//! decode to natively, through the sync API and through `LocalAsyncFile`
//! (feature `async`); and files are written there, with the default options.
//!
//! Natively, this file checks the digests recorded in
//! `tests/data/fingerprints.txt` (`RHIZOID_BLESS=1` rewrites them). On
//! WASM, run with `wasm-bindgen-test-runner` (see CI), it checks the same
//! digests; with the `http` feature, also of a fixture read over HTTP
//! through `fetch`.

use rhizoid_io::io::MemorySink;
use rhizoid_io::objects::{Axis, Hist1};
use rhizoid_io::{
    Datime, File, FileWriter, RNTupleOptions, ReadOptions, TreeOptions, UpdateOptions, Uuid,
    WriteOptions,
};

const FIXTURES: [(&str, &[u8]); 4] = [
    (
        "uproot_trees.root",
        include_bytes!("data/uproot_trees.root"),
    ),
    (
        "uproot_hists.root",
        include_bytes!("data/uproot_hists.root"),
    ),
    (
        "uproot_rntuple.root",
        include_bytes!("data/uproot_rntuple.root"),
    ),
    (
        "root_geometry.root",
        include_bytes!("data/root_geometry.root"),
    ),
];

/// Lists in lists, 63 and 65 deep (`tests/cross/root_deep_lists.C`).
const DEEP_LISTS: &[u8] = include_bytes!("data/root_deep_lists.root");

/// How deep lists nest in a list.
fn lists_deep(list: &rhizoid_io::DynObject) -> usize {
    let mut n = 1;
    let mut at = list;
    while let Some(inner) = at
        .get("fObjects")
        .and_then(rhizoid_io::Value::as_list)
        .and_then(|l| l.first())
        .and_then(rhizoid_io::Value::as_object)
    {
        n += 1;
        at = inner;
    }
    n
}

/// Objects nest 64 deep at most on wasm32 (256 natively): lists 63 deep
/// read, 65 deep are refused there. Natively, they nest deeper than the
/// caller's thread holds in a debug build, and are read on threads of
/// rhizoid's own; on wasm32, which has no threads, the option does nothing.
#[cfg_attr(not(target_arch = "wasm32"), test)]
#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
fn lists_nest_as_deep_as_the_target_reads() {
    let options = ReadOptions::new().deep_threads(true);
    let file = options.open_source(DEEP_LISTS.to_vec()).expect("open");
    let list = file.get_dyn("deep63").expect("63 deep");
    assert_eq!(lists_deep(&list), 63);
    let deeper = file.get_dyn("deep65");
    if cfg!(target_arch = "wasm32") {
        let e = deeper.expect_err("deeper than wasm32 reads");
        assert_eq!(e.kind(), rhizoid_io::ErrorKind::LimitExceeded, "{e}");
    } else {
        assert_eq!(lists_deep(&deeper.expect("65 deep")), 65);
    }
}

/// A file with a histogram, a tree in a directory and an `RNTuple`, written
/// with the default options, and an update of it, read back. Their dates and
/// UUIDs are true ones, except on `wasm32-unknown-unknown` without `async`,
/// which has no clock: there they are those of `reproducible`.
#[cfg_attr(not(target_arch = "wasm32"), test)]
#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
fn files_are_written_with_the_default_options() {
    let write = || {
        let sink = MemorySink::new();
        let f = FileWriter::create_in(sink.clone(), "w.root", WriteOptions::new()).expect("create");
        let axis = Axis::uniform(2, 0.0, 2.0).expect("axis");
        let hist = Hist1::<f64>::new("h", "", axis)
            .with_values_flow(vec![0.0, 1.0, 2.0, 0.0])
            .expect("cells");
        f.put("h", &hist).expect("histogram");
        let x = || [("x", vec![1.5_f32, 2.5].into())];
        f.put_tree("dir/t", x(), TreeOptions::new()).expect("tree");
        f.put_rntuple("nt", x(), RNTupleOptions::new())
            .expect("rntuple");
        f.finish().expect("finish");
        let f = FileWriter::update_in(sink.to_vec(), sink.clone(), UpdateOptions::new())
            .expect("update");
        f.put("later", &hist).expect("histogram");
        f.finish().expect("finish the update");
        File::from_source(sink.take(), ReadOptions::new()).expect("open")
    };
    let file = write();
    for name in ["h", "later"] {
        let hist = file.get::<Hist1<f64>>(name).expect("histogram");
        assert_eq!(hist.values(), [1.0, 2.0], "{name}");
    }
    let tree = file.tree("dir/t").expect("tree");
    let x = tree.column::<f32>("x").expect("branch").read(..);
    assert_eq!(x.expect("read"), [1.5, 2.5]);
    let nt = file.rntuple("nt").expect("rntuple");
    let x = nt.column::<f32>("x").expect("field").read(..);
    assert_eq!(x.expect("read"), [1.5, 2.5]);

    let clock = cfg!(any(not(target_arch = "wasm32"), feature = "async"));
    assert_eq!(file.keys().count(), 4);
    for key in file.keys() {
        if clock {
            assert!(key.datime().to_parts().0 >= 2026, "{key}: {}", key.datime());
        } else {
            assert_eq!(key.datime(), Datime::REPRODUCIBLE, "{key}");
        }
    }
    let uuid = *file.header().uuid();
    if clock {
        assert_ne!(uuid, Uuid::NIL);
        assert_ne!(uuid, *write().header().uuid(), "each file has its own");
    } else {
        assert_eq!(uuid, Uuid::NIL);
    }
}

const RECORD: &str = include_str!("data/fingerprints.txt");

fn is_tree(class: &str) -> bool {
    matches!(class, "TTree" | "TNtuple" | "TNtupleD")
}

/// Keys, objects, and every column in full, as text.
fn fingerprint(file: &File) -> Vec<String> {
    let mut out = Vec::new();
    for k in file.keys() {
        out.push(k.to_string());
        let name = format!("{};{}", k.name(), k.cycle());
        match k.class_name() {
            c if is_tree(c) => {
                let tree = file.tree(&name).expect("tree");
                for b in tree.readable_branches() {
                    let col = tree.read(b.name(), ..);
                    out.push(format!(
                        "{}: {:?}",
                        b.name(),
                        col.map_err(|e| e.to_string())
                    ));
                }
            }
            "ROOT::RNTuple" => {
                let nt = file.rntuple(&name).expect("rntuple");
                for f in nt.fields() {
                    let col = nt.read(f.name(), ..);
                    out.push(format!(
                        "{}: {:?}",
                        f.name(),
                        col.map_err(|e| e.to_string())
                    ));
                }
            }
            "TDirectory" | "TDirectoryFile" => {}
            _ => out.push(format!(
                "{:?}",
                file.get_dyn(&name).map_err(|e| e.to_string())
            )),
        }
    }
    out
}

/// The digest of a fingerprint: its length and its XXH3.
fn digest(lines: &[String]) -> String {
    let text = lines.join("\n");
    format!(
        "{} {:016x}",
        lines.len(),
        xxhash_rust::xxh3::xxh3_64(text.as_bytes())
    )
}

fn recorded(name: &str) -> Option<&'static str> {
    RECORD
        .lines()
        .find_map(|l| l.strip_prefix(name)?.strip_prefix(' '))
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn native_digests_match_the_record() {
    use std::fmt::Write as _;
    let mut record = String::new();
    for (name, bytes) in FIXTURES {
        let file = ReadOptions::new()
            .deep_threads(true)
            .open_source(bytes.to_vec())
            .expect("open");
        let d = digest(&fingerprint(&file));
        writeln!(record, "{name} {d}").expect("write");
        if std::env::var_os("RHIZOID_BLESS").is_none() {
            assert_eq!(
                recorded(name),
                Some(d.as_str()),
                "{name}: rerun with RHIZOID_BLESS=1 after a deliberate change"
            );
        }
    }
    if std::env::var_os("RHIZOID_BLESS").is_some() {
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/fingerprints.txt");
        std::fs::write(path, record).expect("write the record");
    }
}

#[cfg(target_arch = "wasm32")]
mod wasm {
    #[cfg(feature = "async")]
    use rhizoid_io::LocalAsyncFile;
    use wasm_bindgen_test::wasm_bindgen_test;

    use super::*;

    /// The same, through a `LocalAsyncFile`.
    #[cfg(feature = "async")]
    async fn fingerprint_async(file: &LocalAsyncFile) -> Vec<String> {
        let mut out = Vec::new();
        for k in file.keys() {
            out.push(k.to_string());
            let name = format!("{};{}", k.name(), k.cycle());
            match k.class_name() {
                c if is_tree(c) => {
                    let tree = file.tree(&name).await.expect("tree");
                    for b in tree.readable_branches() {
                        let col = tree.read(b.name(), ..).await;
                        out.push(format!(
                            "{}: {:?}",
                            b.name(),
                            col.map_err(|e| e.to_string())
                        ));
                    }
                }
                "ROOT::RNTuple" => {
                    let nt = file.rntuple(&name).await.expect("rntuple");
                    for f in nt.fields() {
                        let col = nt.read(f.name(), ..).await;
                        out.push(format!(
                            "{}: {:?}",
                            f.name(),
                            col.map_err(|e| e.to_string())
                        ));
                    }
                }
                "TDirectory" | "TDirectoryFile" => {}
                _ => out.push(format!(
                    "{:?}",
                    file.get_dyn(&name).await.map_err(|e| e.to_string())
                )),
            }
        }
        out
    }

    #[wasm_bindgen_test]
    fn sync_reads_decode_as_natively() {
        for (name, bytes) in FIXTURES {
            let file = File::from_source(bytes.to_vec(), ReadOptions::new()).expect("open");
            assert_eq!(
                Some(digest(&fingerprint(&file)).as_str()),
                recorded(name),
                "{name}"
            );
        }
    }

    #[cfg(feature = "async")]
    #[wasm_bindgen_test]
    async fn async_reads_decode_as_natively() {
        for (name, bytes) in FIXTURES {
            let file = File::open_local_async(bytes.to_vec(), ReadOptions::new())
                .await
                .expect("open");
            assert_eq!(
                Some(digest(&fingerprint_async(&file).await).as_str()),
                recorded(name),
                "{name}"
            );
        }
    }

    /// `AsyncHttpSource` through the runtime's `fetch`: a fixture served by
    /// `tools/range-server.mjs`, at the address `RHIZOID_WASM_HTTP` names
    /// when the test is built (CI's `wasm` job), decodes as natively.
    #[cfg(all(feature = "async", feature = "http"))]
    #[wasm_bindgen_test]
    #[expect(
        clippy::option_env_unwrap,
        reason = "built without the server's address, the test fails, saying so"
    )]
    async fn fetch_reads_as_natively() {
        use rhizoid_io::io::{AsyncHttpSource, Coalesce, CoalesceOptions, HttpOptions};

        let server = option_env!("RHIZOID_WASM_HTTP").expect(
            "built without RHIZOID_WASM_HTTP: start `node tools/range-server.mjs \
             crates/rhizoid-io/tests/data 8787` and build with \
             RHIZOID_WASM_HTTP=http://127.0.0.1:8787",
        );
        let (name, _) = FIXTURES[0];
        let source = Coalesce::new(
            AsyncHttpSource::new(
                format!("{server}/{name}"),
                AsyncHttpSource::client_builder()
                    .expect("client")
                    .build()
                    .expect("client"),
                HttpOptions::new(),
            )
            .await
            .expect("open over fetch"),
            CoalesceOptions::new(),
        );
        let file = File::open_local_async(source, ReadOptions::new())
            .await
            .expect("open");
        assert_eq!(
            Some(digest(&fingerprint_async(&file).await).as_str()),
            recorded(name),
            "{name}"
        );
    }

    /// Two UUIDs of one module differ even without `Math.random()`, but two
    /// pages would make the same ones in the same millisecond. The test
    /// counts the calls, as one module cannot see what another makes.
    #[cfg(feature = "async")]
    #[wasm_bindgen_test]
    fn uuids_use_the_random_numbers_of_javascript() {
        js_sys::eval(
            "globalThis.randomCalls = 0;
             const random = Math.random;
             Math.random = () => { globalThis.randomCalls += 1; return random(); };",
        )
        .expect("count the calls");
        let _ = Uuid::new_random();
        let calls = js_sys::eval("globalThis.randomCalls").expect("the count");
        assert_eq!(calls.as_f64(), Some(2.0), "one for each half");
    }

    #[cfg(feature = "async")]
    #[wasm_bindgen_test]
    async fn batches_stream_on_wasm() {
        let (_, bytes) = FIXTURES[0];
        let sync = File::from_source(bytes.to_vec(), ReadOptions::new()).expect("open");
        let file = File::open_local_async(bytes.to_vec(), ReadOptions::new())
            .await
            .expect("open");
        let tree = sync.tree("events").expect("tree");
        let atree = file.tree("events").await.expect("tree");
        let expected: Vec<String> = tree
            .reader()
            .build()
            .expect("reader")
            .map(|b| format!("{b:?}"))
            .collect();
        let mut stream = atree.reader().build().expect("reader");
        let mut got = Vec::new();
        while let Some(cluster) = stream.next_cluster().await.expect("fetch") {
            got.push(format!("{:?}", cluster.decode()));
        }
        assert_eq!(got, expected);
    }
}
