//! What the other tests left unpinned (found by mutation testing): whether
//! the async handles are empty and which columns a batch stream reads, and
//! a TLS handshake an XRootD server hangs up on, which is retried.

#[cfg(all(feature = "xrootd-tls", not(target_arch = "wasm32")))]
mod support;

#[cfg(feature = "async")]
mod asynchronous {
    use std::future::Future;
    use std::pin::pin;
    use std::sync::Arc;
    use std::task::{Context, Poll, Wake, Waker};

    use rhizoid_io::io::MemorySink;
    use rhizoid_io::tree::TreeOptions;
    use rhizoid_io::{File, FileWriter, RNTupleOptions, ReadOptions, WriteOptions};

    struct Unpark(std::thread::Thread);

    impl Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }

    /// A minimal executor: polls on this thread, parking while pending.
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

    /// A tree and an `RNTuple` of three entries, and one of each with none.
    fn file() -> Vec<u8> {
        let sink = MemorySink::new();
        let f = FileWriter::create_in(sink.clone(), "survivors.root", WriteOptions::new())
            .expect("create");
        f.put_tree(
            "full",
            [("x", vec![1.0_f64, 2.0, 3.0].into())],
            TreeOptions::new(),
        )
        .expect("a tree");
        f.put_tree(
            "none",
            [("x", Vec::<f64>::new().into())],
            TreeOptions::new(),
        )
        .expect("an empty tree");
        f.put_rntuple(
            "nt_full",
            [("x", vec![1.0_f64, 2.0, 3.0].into())],
            RNTupleOptions::new(),
        )
        .expect("an RNTuple");
        f.put_rntuple(
            "nt_none",
            [("x", Vec::<f64>::new().into())],
            RNTupleOptions::new(),
        )
        .expect("an empty RNTuple");
        f.finish().expect("finish");
        sink.take()
    }

    #[test]
    fn async_handles_say_whether_they_are_empty() {
        let file = block_on(File::open_async(file(), ReadOptions::new())).expect("open");
        let full = block_on(file.tree("full")).expect("tree");
        let none = block_on(file.tree("none")).expect("tree");
        assert_eq!((full.len(), full.is_empty()), (3, false));
        assert_eq!((none.len(), none.is_empty()), (0, true));
        let full = block_on(file.rntuple("nt_full")).expect("rntuple");
        let none = block_on(file.rntuple("nt_none")).expect("rntuple");
        assert_eq!((full.len(), full.is_empty()), (3, false));
        assert_eq!((none.len(), none.is_empty()), (0, true));
    }

    #[test]
    fn batch_streams_name_their_columns() {
        let file = block_on(File::open_async(file(), ReadOptions::new())).expect("open");
        let tree = block_on(file.tree("full")).expect("tree");
        let stream = tree.reader().projection(["x"]).build().expect("reader");
        assert_eq!(stream.columns().to_vec(), vec!["x".to_owned()]);
        let nt = block_on(file.rntuple("nt_full")).expect("rntuple");
        let stream = nt.reader().projection(["x"]).build().expect("reader");
        assert_eq!(stream.columns().to_vec(), vec!["x".to_owned()]);
    }
}

#[cfg(all(feature = "xrootd-tls", not(target_arch = "wasm32")))]
mod xrootd {
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use rhizoid_io::io::{TlsConfig, XrootdOptions, XrootdSource};

    use super::support::xrootd_server::Server;

    /// A server that asks for TLS and has none hangs up as the handshake
    /// starts: a lost connection, retried as many times as asked, not a
    /// certificate that does not check.
    #[test]
    fn a_tls_handshake_the_server_hangs_up_on_is_retried() {
        let server = Server::start(Vec::new());
        server.behaviour.tls_required.store(true, Ordering::Relaxed);
        let provider = Arc::new(rustls_graviola::default_provider());
        let config = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("versions")
            .with_root_certificates(rustls::RootCertStore::empty())
            .with_no_client_auth();
        let options = XrootdOptions::new()
            .backoff(Duration::from_millis(1))
            .timeout(Duration::from_secs(10))
            .retries(2)
            .tls(TlsConfig::new(config));
        let e = XrootdSource::new(&server.url("f.root"), options).expect_err("no TLS");
        assert!(e.to_string().contains("(after 2 retries)"), "{e}");
        assert_eq!(server.behaviour.connections.load(Ordering::Relaxed), 3);
    }
}
