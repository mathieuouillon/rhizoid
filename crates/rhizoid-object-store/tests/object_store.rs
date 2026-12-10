//! `ObjectStoreSource` reads every fixture like a local file; a replaced
//! object is refused. (The stores of `from_url` that use the network are
//! tested in the crate, where their options can be given without the
//! environment.)

use std::path::{Path, PathBuf};
use std::sync::Arc;

use object_store::ObjectStoreExt as _;
use object_store::local::LocalFileSystem;
use object_store::memory::InMemory;
use rhizoid_io::io::ReadAt;
use rhizoid_io::{File, FileOffset};
use rhizoid_object_store::{ObjectStoreSource, Runtime};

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
        let wrapped = open(ObjectStoreSource::open(&rt, store.clone(), name).expect("source"));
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
                let source = ObjectStoreSource::open_async(store, name)
                    .await
                    .expect("source");
                let file = File::open_async(source).await.expect("open");
                fingerprint_async(&file).await
            });
            assert_eq!(got, local, "{name} through {label}");
        }
    }
    // The source can be made and dropped inside a runtime.
    rt.block_on(async {
        let s = ObjectStoreSource::new_async(local_store, FIXTURES[0])
            .await
            .expect("source");
        drop(s);
    });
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
    assert!(e.to_string().contains("changed"), "{e}");

    // From inside a runtime the sync methods refuse to block it.
    let e = rt
        .block_on(async { source.read_at(FileOffset::new(0)..FileOffset::new(4)) })
        .expect_err("inside a runtime");
    assert_eq!(e.kind(), std::io::ErrorKind::Unsupported);
    assert_eq!(
        e.to_string(),
        "a synchronous call of rhizoid-object-store was made from inside an async runtime, \
         which it would block; use the `_async` constructors and the AsyncReadAt \
         implementation there"
    );
}

/// The runtime runs until its last clone is dropped, and that drop does
/// not panic, inside an async runtime either; a source opened from async
/// code has no sync reads.
#[test]
fn the_runtime_is_the_callers() {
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

    // Dropped inside an async runtime, the last clone stops its threads
    // without waiting (tokio's own runtime would panic there).
    let outer = runtime();
    let rt = Runtime::start().expect("runtime");
    outer.block_on(async move { drop(rt) });
    let rt = Runtime::start().expect("runtime");
    let source = ObjectStoreSource::new(&rt, store.clone(), FIXTURES[0]).expect("source");
    drop(rt);
    outer.block_on(async move { drop(source) });

    let source = outer
        .block_on(ObjectStoreSource::new_async(store, FIXTURES[0]))
        .expect("source");
    let e = source
        .read_at(FileOffset::new(0)..FileOffset::new(4))
        .expect_err("no runtime");
    assert_eq!(e.kind(), std::io::ErrorKind::Unsupported);
    assert_eq!(
        e.to_string(),
        "uproot_trees.root: the source was opened from async code (`new_async`, `open_async` \
         or `from_url_async`), and has no runtime for synchronous reads; open it with `new`, \
         `open` or `from_url`, or read it through AsyncReadAt"
    );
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

    let file = ObjectStoreSink::create(&rt, store.clone(), "runs/out.root").expect("create");
    assert_eq!(file.name(), "out.root");
    file.put("note", &Named::new("note", "in a store"))
        .expect("put");
    let mut tree = file
        .mkdir("data")
        .expect("mkdir")
        .tree::<Event>("Events")
        .expect("tree");
    tree.extend(&events).expect("fill");
    tree.finish().expect("tree");
    assert!(
        !exists("runs/out.root"),
        "nothing is uploaded before the end"
    );
    file.finish().expect("finish");
    assert!(exists("runs/out.root"));

    let source = ObjectStoreSource::open(&rt, store.clone(), "runs/out.root").expect("source");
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
    let file = ObjectStoreSink::create(&rt, store.clone(), "runs/dropped.root").expect("create");
    file.put("note", &Named::new("note", "never uploaded"))
        .expect("put");
    drop(file);
    assert!(!exists("runs/dropped.root"));

    // Aborted: no object.
    let file = ObjectStoreSink::create(&rt, store.clone(), "runs/aborted.root").expect("create");
    file.put("note", &Named::new("note", "never uploaded"))
        .expect("put");
    file.abort().expect("abort");
    assert!(!exists("runs/aborted.root"));

    // With a writer dropped before its `finish`: the file is not
    // completed, so nothing is uploaded.
    let file = ObjectStoreSink::create(&rt, store.clone(), "runs/writer.root").expect("create");
    file.put("note", &Named::new("note", "never uploaded"))
        .expect("put");
    let mut tree = file.tree::<Event>("Events").expect("tree");
    tree.extend(&events).expect("fill");
    drop(tree);
    let e = file.finish().expect_err("writer dropped");
    assert_eq!(e.kind(), rhizoid_io::ErrorKind::InvalidInput);
    assert!(!exists("runs/writer.root"));

    // Whose closure failed: no object either.
    let e = ObjectStoreSink::create(&rt, store.clone(), "runs/failed.root")
        .expect("create")
        .scope(|f| {
            f.put("note", &Named::new("note", "never uploaded"))?;
            Err::<(), _>(rhizoid_io::Error::custom("the body failed"))
        })
        .expect_err("body error");
    assert_eq!(e.to_string(), "the body failed");
    assert!(!exists("runs/failed.root"));
}

/// From async code a file is written into memory, which never waits, and
/// its bytes are uploaded with `.await`: nothing blocks the runtime.
#[test]
fn files_are_written_from_async_code() {
    use rhizoid_io::FileWriter;
    use rhizoid_io::io::MemorySink;
    use rhizoid_io::objects::Named;

    let store = Arc::new(InMemory::new());
    let (title, runs) = runtime().block_on(async {
        let sink = MemorySink::new();
        let file = FileWriter::to_sink(Box::new(sink.clone()), "out.root").expect("start");
        file.put("note", &Named::new("note", "from a task"))
            .expect("put");
        let options = rhizoid_io::tree::TreeOptions::new().column_names(["run"]);
        let mut tree = file.tree_with::<(i32,)>("t", options).expect("tree");
        tree.extend((0..300).map(|i| (i,)).collect::<Vec<_>>())
            .expect("fill");
        tree.finish().expect("tree");
        file.finish().expect("finish");

        let path = object_store::path::Path::from("runs/out.root");
        store.put(&path, sink.take().into()).await.expect("put");
        assert!(sink.is_empty(), "the bytes were moved, not copied");

        let source = ObjectStoreSource::new_async(store.clone(), "runs/out.root")
            .await
            .expect("source");
        let file = File::open_async(source).await.expect("open");
        let note: Named = file.get("note").await.expect("note");
        let tree = file.tree("t").await.expect("tree");
        let runs: Vec<i32> = tree
            .column::<i32>("run")
            .expect("branch")
            .read(..)
            .await
            .expect("read");
        (note.title().to_owned(), runs)
    });
    assert_eq!(title, "from a task");
    assert_eq!(runs, (0..300).collect::<Vec<_>>());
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
