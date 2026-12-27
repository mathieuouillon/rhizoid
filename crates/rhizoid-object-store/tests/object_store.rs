//! `ObjectStoreSource` and `AsyncObjectStoreSource` read every fixture
//! like a local file; a replaced object is refused; the caller's runtime
//! runs the sync API, from any thread. (The stores of `from_url` that use the network are
//! tested in the crate, where their options can be given without the
//! environment.)

use std::path::{Path, PathBuf};
use std::sync::Arc;

use object_store::ObjectStoreExt as _;
use object_store::local::LocalFileSystem;
use object_store::memory::InMemory;
use rhizoid_io::io::{Coalesce, CoalesceOptions, ReadAt, ReadCache};
use rhizoid_io::tree::TreeOptions;
use rhizoid_io::{File, FileOffset, FileWriter};
use rhizoid_object_store::{AsyncObjectStoreSource, ObjectStoreSource, Runtime};

const FIXTURES: [&str; 2] = ["uproot_trees.root", "uproot_hists.root"];

fn data_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../rhizoid-io/tests/data")
}

/// Keys, objects, and every readable branch, as text.
fn fingerprint(file: &File) -> Vec<String> {
    let mut out = Vec::new();
    for k in file.keys() {
        out.push(k.to_string());
        let name = format!("{};{}", k.name(), k.cycle());
        if k.class_name() == "TTree" {
            let tree = file.tree(&name).expect("tree");
            for b in tree.readable_branches() {
                out.push(format!(
                    "{}: {:?}",
                    b.unique_name(),
                    tree.read(b.unique_name(), ..).map_err(|e| e.to_string())
                ));
            }
        } else {
            out.push(format!(
                "{:?}",
                file.get_dyn(&name).map_err(|e| e.to_string())
            ));
        }
    }
    out
}

/// The same as [`fingerprint`], through the async API.
async fn fingerprint_async(file: &rhizoid_io::AsyncFile) -> Vec<String> {
    let mut out = Vec::new();
    for k in file.keys() {
        out.push(k.to_string());
        let name = format!("{};{}", k.name(), k.cycle());
        if k.class_name() == "TTree" {
            let tree = file.tree(&name).await.expect("tree");
            for b in tree.readable_branches() {
                out.push(format!(
                    "{}: {:?}",
                    b.unique_name(),
                    tree.read(b.unique_name(), ..)
                        .await
                        .map_err(|e| e.to_string())
                ));
            }
        } else {
            out.push(format!(
                "{:?}",
                file.get_dyn(&name).await.map_err(|e| e.to_string())
            ));
        }
    }
    out
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("rt")
}

fn open(source: impl ReadAt + 'static) -> File {
    File::from_source(source).expect("open")
}

#[test]
fn local_store_reads_like_a_local_file() {
    let rt = Runtime::start().expect("runtime");
    let store = Arc::new(LocalFileSystem::new_with_prefix(data_dir()).expect("store"));
    for name in FIXTURES {
        let local = fingerprint(&File::open(data_dir().join(name)).expect("local"));
        let direct = open(ObjectStoreSource::new(&rt, store.clone(), name).expect("source"));
        assert_eq!(fingerprint(&direct), local, "{name}");
        let wrapped = open(ReadCache::new(Coalesce::new(
            ObjectStoreSource::new(&rt, store.clone(), name).expect("source"),
            CoalesceOptions::new(),
        )));
        assert_eq!(fingerprint(&wrapped), local, "{name}, coalesced");
    }
    let url = format!(
        "file:///{}",
        data_dir()
            .join(FIXTURES[0])
            .canonicalize()
            .expect("path")
            .display()
            .to_string()
            .replace('\\', "/")
            .trim_start_matches("//?/")
            .trim_start_matches('/')
    );
    let from_url = open(ObjectStoreSource::from_url(&rt, &url).expect("file url"));
    assert_eq!(from_url.tree("events").expect("tree").len(), 1001);
    let e = ObjectStoreSource::new(&rt, store, "missing.root").expect_err("absent");
    assert_eq!(e.kind(), std::io::ErrorKind::NotFound);
}

#[test]
fn async_reads_match_sync_reads() {
    let local_store = Arc::new(LocalFileSystem::new_with_prefix(data_dir()).expect("store"));
    let memory = Arc::new(InMemory::new());
    let rt = runtime();
    for name in FIXTURES {
        let local = fingerprint(&File::open(data_dir().join(name)).expect("local"));
        let bytes = std::fs::read(data_dir().join(name)).expect("read");
        rt.block_on(memory.put(&object_store::path::Path::from(name), bytes.into()))
            .expect("put");
        for (label, store) in [
            (
                "local",
                local_store.clone() as Arc<dyn object_store::ObjectStore>,
            ),
            (
                "memory",
                memory.clone() as Arc<dyn object_store::ObjectStore>,
            ),
        ] {
            let got = rt.block_on(async {
                let source = Coalesce::new(
                    AsyncObjectStoreSource::new(store, name)
                        .await
                        .expect("source"),
                    CoalesceOptions::new(),
                );
                let file = File::open_async(source).await.expect("open");
                fingerprint_async(&file).await
            });
            assert_eq!(got, local, "{name} through {label}");
        }
    }
    // The source can be made and dropped inside a runtime.
    rt.block_on(async {
        let s = AsyncObjectStoreSource::new(local_store, FIXTURES[0])
            .await
            .expect("source");
        assert_eq!(s.path().as_ref(), FIXTURES[0]);
        drop(s);
    });
}

/// As of the other sources: a range that ends past the object is an error,
/// without bytes in it too.
#[test]
fn a_range_past_the_end_is_refused() {
    let rt = runtime();
    let store = Arc::new(InMemory::new());
    let path = object_store::path::Path::from("f");
    rt.block_on(store.put(&path, b"0123456789".to_vec().into()))
        .expect("put");
    let sync_rt = Runtime::start().expect("runtime");
    let source = ObjectStoreSource::new(&sync_rt, store, "f").expect("source");
    let read = |a, b| source.read_at(FileOffset::new(a)..FileOffset::new(b));
    assert_eq!(read(8, 10).expect("the end")[..], b"89"[..]);
    assert_eq!(read(10, 10).expect("nothing").len(), 0);
    for (a, b) in [(8, 11), (11, 11)] {
        let e = read(a, b).expect_err("past the end");
        assert_eq!(e.kind(), std::io::ErrorKind::UnexpectedEof, "{e}");
    }
}

#[test]
fn a_replaced_object_is_refused() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("rt");
    let store = Arc::new(InMemory::new());
    let path = object_store::path::Path::from("f.root");
    let v1 = std::fs::read(data_dir().join(FIXTURES[1])).expect("read");
    rt.block_on(store.put(&path, v1.clone().into()))
        .expect("put");
    let sync_rt = Runtime::start().expect("runtime");
    let source = ObjectStoreSource::new(&sync_rt, store.clone(), "f.root").expect("source");
    assert_eq!(
        source
            .read_at(FileOffset::new(0)..FileOffset::new(4))
            .expect("read")
            .as_ref(),
        b"root"
    );

    let mut v2 = v1;
    v2[200] ^= 1;
    rt.block_on(store.put(&path, v2.into())).expect("put");
    let e = source
        .read_at(FileOffset::new(0)..FileOffset::new(4))
        .expect_err("changed");
    // Refused by the store, which was given the `ETag`: not found in the
    // answer, whose bytes would have been fetched.
    let said = "the object changed in the store while it was read: Request precondition failure";
    assert!(e.to_string().starts_with(said), "{e}");
}

/// A sync call blocks only the thread that makes it: from a tokio
/// runtime's `spawn_blocking`, and even on one of its worker threads, it
/// runs on the caller's `Runtime`.
#[test]
fn the_sync_api_works_from_async_code() {
    use rhizoid_io::objects::Named;
    use rhizoid_object_store::ObjectStoreSink;

    let outer = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .build()
        .expect("rt");
    let rt = Runtime::start().expect("runtime");
    let store = Arc::new(LocalFileSystem::new_with_prefix(data_dir()).expect("store"));
    let source = ObjectStoreSource::new(&rt, store, FIXTURES[0]).expect("source");
    let head = outer
        .block_on(
            outer.spawn_blocking(move || source.read_at(FileOffset::new(0)..FileOffset::new(4))),
        )
        .expect("task")
        .expect("read");
    assert_eq!(head.as_ref(), b"root");

    // The documented way to write from async code.
    let store = Arc::new(InMemory::new());
    let (writer_rt, writer_store) = (rt.clone(), store.clone());
    outer
        .block_on(outer.spawn_blocking(move || {
            let file = FileWriter::create_in(
                Box::new(ObjectStoreSink::new(
                    &writer_rt,
                    writer_store,
                    "runs/out.root",
                )),
                "out.root",
            )?;
            file.put("note", &Named::new("note", "from a task"))?;
            file.finish()
        }))
        .expect("task")
        .expect("finish");
    let source = ReadCache::new(Coalesce::new(
        ObjectStoreSource::new(&rt, store.clone(), "runs/out.root").expect("source"),
        CoalesceOptions::new(),
    ));
    let note: Named = File::from_source(source)
        .expect("open")
        .get("note")
        .expect("note");
    assert_eq!(note.title(), "from a task");

    // On a worker thread itself it blocks that thread, as std's I/O would,
    // but neither panics nor stalls.
    let source = ObjectStoreSource::new(&rt, store, "runs/out.root").expect("source");
    assert_eq!(source.path().as_ref(), "runs/out.root");
    let head = outer
        .block_on(async move { source.read_at(FileOffset::new(0)..FileOffset::new(4)) })
        .expect("read");
    assert_eq!(head.as_ref(), b"root");
}

/// The runtime runs until its last clone is dropped, and that drop neither
/// panics nor waits, inside an async runtime too.
#[test]
fn the_runtime_is_the_callers() {
    use rhizoid_io::objects::Named;
    use rhizoid_object_store::ObjectStoreSink;

    let store = Arc::new(LocalFileSystem::new_with_prefix(data_dir()).expect("store"));
    let rt = Runtime::start().expect("runtime");
    let source = ObjectStoreSource::new(&rt, store.clone(), FIXTURES[0]).expect("source");
    // The source keeps a clone: it reads after the caller's is dropped.
    drop(rt);
    assert_eq!(
        source
            .read_at(FileOffset::new(0)..FileOffset::new(4))
            .expect("read")
            .as_ref(),
        b"root"
    );
    drop(source);

    // So does a sink: it uploads after the caller's is dropped.
    let memory = Arc::new(InMemory::new());
    let rt = Runtime::start().expect("runtime");
    let file = FileWriter::create_in(
        Box::new(ObjectStoreSink::new(&rt, memory.clone(), "runs/late.root")),
        "late.root",
    )
    .expect("create");
    drop(rt);
    file.put("note", &Named::new("note", "late")).expect("put");
    file.finish().expect("finish");
    let rt = Runtime::start().expect("runtime");
    let source = ReadCache::new(Coalesce::new(
        ObjectStoreSource::new(&rt, memory, "runs/late.root").expect("source"),
        CoalesceOptions::new(),
    ));
    assert!(File::from_source(source).expect("open").contains("note"));
    drop(rt);

    // Dropped inside an async runtime, the last clone stops its threads
    // without waiting (tokio's own runtime would panic there).
    let outer = runtime();
    let rt = Runtime::start().expect("runtime");
    outer.block_on(async move { drop(rt) });
    let rt = Runtime::start().expect("runtime");
    let source = ObjectStoreSource::new(&rt, store, FIXTURES[0]).expect("source");
    drop(rt);
    outer.block_on(async move { drop(source) });
}

/// A file written to a store is uploaded when it is finished, whole: a
/// tree and objects read back, and a file not finished leaves nothing.
#[test]
fn files_are_written_to_a_store() {
    use rhizoid_io::Root;
    use rhizoid_io::objects::Named;
    use rhizoid_object_store::ObjectStoreSink;

    #[derive(Root, Clone, Debug, PartialEq)]
    struct Event {
        run: i32,
        pt: Vec<f32>,
    }
    let events: Vec<Event> = (0..500)
        .map(|i| Event {
            run: i,
            pt: (0..i % 3)
                .map(|k| f32::from(i16::try_from(i + k).expect("small")))
                .collect(),
        })
        .collect();

    let rt = Runtime::start().expect("runtime");
    let store = Arc::new(InMemory::new());
    let exists = |path: &str| {
        let store = store.clone();
        let path = object_store::path::Path::from(path);
        runtime().block_on(async move { store.head(&path).await.is_ok() })
    };
    // A file `runs/NAME` of the store.
    let start = |name: &str| {
        let sink = ObjectStoreSink::new(&rt, store.clone(), format!("runs/{name}"));
        FileWriter::create_in(sink, name).expect("create")
    };

    let file = start("out.root");
    assert_eq!(file.name(), "out.root");
    file.put("note", &Named::new("note", "in a store"))
        .expect("put");
    let mut tree = file
        .mkdir("data")
        .expect("mkdir")
        .tree::<Event>("Events", TreeOptions::new())
        .expect("tree");
    tree.extend(&events).expect("fill");
    tree.finish().expect("tree");
    assert!(
        !exists("runs/out.root"),
        "nothing is uploaded before the end"
    );
    file.finish().expect("finish");
    assert!(exists("runs/out.root"));

    let source = ReadCache::new(Coalesce::new(
        ObjectStoreSource::new(&rt, store.clone(), "runs/out.root").expect("source"),
        CoalesceOptions::new(),
    ));
    let file = File::from_source(source).expect("open");
    assert!(file.check().expect("check").is_ok());
    assert_eq!(
        file.get::<Named>("note").expect("note").title(),
        "in a store"
    );
    let back: Vec<Event> = file
        .tree("data/Events")
        .expect("tree")
        .rows::<Event>()
        .expect("rows")
        .collect::<rhizoid_io::Result<_>>()
        .expect("read");
    assert_eq!(back, events);

    // Dropped unfinished: no object.
    let file = start("dropped.root");
    file.put("note", &Named::new("note", "never uploaded"))
        .expect("put");
    drop(file);
    assert!(!exists("runs/dropped.root"));

    // Aborted: no object.
    let file = start("aborted.root");
    file.put("note", &Named::new("note", "never uploaded"))
        .expect("put");
    file.abort().expect("abort");
    assert!(!exists("runs/aborted.root"));

    // With a writer dropped before its `finish`: the file is not
    // completed, so nothing is uploaded.
    let file = start("writer.root");
    file.put("note", &Named::new("note", "never uploaded"))
        .expect("put");
    let mut tree = file
        .tree::<Event>("Events", TreeOptions::new())
        .expect("tree");
    tree.extend(&events).expect("fill");
    drop(tree);
    let e = file.finish().expect_err("writer dropped");
    assert_eq!(e.kind(), rhizoid_io::ErrorKind::InvalidInput);
    assert!(!exists("runs/writer.root"));
}

/// A store built by hand without `WithRhizoid` has no HTTP client (whose
/// TLS would be C): its `build` says so.
#[cfg(feature = "aws")]
#[test]
fn stores_built_by_hand_without_rhizoid_have_no_client() {
    let e = object_store::aws::AmazonS3Builder::new()
        .with_bucket_name("bucket")
        .with_region("eu-west-3")
        .with_access_key_id("AKIAIOSFODNN7EXAMPLE")
        .with_secret_access_key("secret")
        .build()
        .expect_err("no client");
    // object_store's own advice, to turn on its `reqwest` feature, would
    // stop the program: the crate's documentation says why.
    assert_eq!(
        e.to_string(),
        "Operation not supported: no built-in HTTP transport: enable the `reqwest` feature or \
         supply a custom HttpConnector via `.with_http_connector(...)`"
    );
}
