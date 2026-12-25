//! [`XrootdSink`]: a file written over XRootD, new or updated in place.

use std::io;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use bytes::Bytes;
use rhizoid_source::{FileOffset, ReadAt, WriteAt};

use super::xrootd::{
    Connection, Failure, Plan, XrootdOptions, call, check_ranges, opened, retrying, run_ops,
};
use super::xrootd_proto::{self as proto, FileHandle, Url};

/// The most bytes in one `kXR_write`: enough to keep requests few, small
/// enough that one never holds a connection for long.
const MAX_WRITE: usize = 8 << 20;

/// A file on an XRootD server (`root://`, or `roots://` with the
/// `xrootd-tls` feature), written as it is produced: a new one
/// ([`new`](Self::new), given to
/// [`FileWriter::create_in`](crate::FileWriter::create_in)), or one there is,
/// updated in place
/// ([`FileWriter::update_xrootd`](crate::FileWriter::update_xrootd)).
///
/// A new file replaces one of the same path, and its directories are made.
/// It is open on the server from the start, and is closed by the writer's
/// `finish` or `abort` (`kXR_close`, its answer waited for), which report
/// an error closing it. A sink dropped otherwise sends nothing and waits
/// for nothing: dropping it ends the connection, the server closes the
/// file with it, and the file is left as the server leaves it. A new file
/// left so is "not closed", which readers recover, as a local one is;
/// storage that keeps a new file only once it is closed without an error
/// (EOS, a server that persists on a successful close) deletes it. An
/// update left so reads as it was (see
/// [`FileWriter::update_xrootd`](crate::FileWriter::update_xrootd)).
///
/// ```no_run
/// use rhizoid_io::io::{XrootdOptions, XrootdSink};
/// use rhizoid_io::objects::Named;
/// use rhizoid_io::{FileWriter, WriteOptions};
///
/// let url = "root://storage.example.org//store/user/run.root";
/// let sink = XrootdSink::new(url, XrootdOptions::new())?;
/// let file = FileWriter::create_in(sink, "run.root", WriteOptions::new())?;
/// file.put("note", &Named::new("note", "written over XRootD"))?;
/// file.finish()?;
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
///
/// Logins are those of [`XrootdSource`](super::XrootdSource): `unix`, a
/// bearer token over TLS, or an X.509 proxy (`xrootd-gsi`). A write that
/// fails is not tried again on another connection: a new file is then of
/// unknown content, and the error says so; an update says how far it went
/// (see [`FileWriter::update_xrootd`](crate::FileWriter::update_xrootd)).
pub struct XrootdSink {
    /// `None` once closed. An update reads the file on it too.
    conn: Option<Arc<Connection>>,
    fh: FileHandle,
    url: Url,
    options: XrootdOptions,
    given: String,
    /// A request of this sink failed with the connection lost, and said
    /// so: the server closed the file with the connection.
    lost: AtomicBool,
}

impl core::fmt::Debug for XrootdSink {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("XrootdSink")
            .field("url", &self.given)
            .finish_non_exhaustive()
    }
}

impl XrootdSink {
    /// Opens a new file at `url` with `options`. Give it to
    /// [`FileWriter::create_in`](crate::FileWriter::create_in).
    ///
    /// # Errors
    ///
    /// If the URL is not a `root://` URL, the server cannot be reached or
    /// logged in to, or it refuses the file.
    pub fn new(url: &str, options: XrootdOptions) -> io::Result<Self> {
        let start = Url::parse(url)?;
        // Opening is safe to try again: nothing is written yet.
        let (conn, fh, at) = retrying(&options, &start, || {
            opened(&start, &options, |conn, url| {
                let path = url.open_path();
                let body = call(&conn, url, &options, |sid| proto::open_new(sid, &path))?;
                let (fh, _) = proto::parse_open(&body).map_err(Failure::Fatal)?;
                Ok((conn, fh, url.clone()))
            })
        })?;
        Ok(Self {
            conn: Some(Arc::new(conn)),
            fh,
            url: at,
            options,
            given: url.to_owned(),
            lost: AtomicBool::new(false),
        })
    }

    /// Opens the file at `url`, which must be there, to update it in place:
    /// the sink, and what reads the file, on the same handle (a server lets
    /// one client at a time have a file open for writing, and keeps readers
    /// out meanwhile).
    pub(crate) fn open_update(
        url: &str,
        options: XrootdOptions,
    ) -> io::Result<(Self, UpdateReader)> {
        let asked = Url::parse(url)?;
        // Opening is safe to try again: nothing is written yet. (An open
        // whose answer was lost may hold the file a while: the next is
        // then refused, as the file is open for writing.)
        let (conn, fh, len, at) = retrying(&options, &asked, || {
            opened(&asked, &options, |conn, url| {
                let path = url.open_path();
                let body = call(&conn, url, &options, |sid| proto::open_update(sid, &path))?;
                let (fh, stat) = proto::parse_open(&body).map_err(Failure::Fatal)?;
                let stat = if let Some(s) = stat {
                    s
                } else {
                    let body = call(&conn, url, &options, |sid| proto::stat(sid, fh))?;
                    proto::parse_stat(&body).map_err(Failure::Fatal)?
                };
                let stat = stat.check_file().map_err(Failure::Fatal)?;
                Ok((Arc::new(conn), fh, stat.size, url.clone()))
            })
        })?;
        let reader = UpdateReader {
            conn: Arc::clone(&conn),
            fh,
            len,
            url: at.clone(),
            options: options.clone(),
        };
        let sink = Self {
            conn: Some(conn),
            fh,
            url: at,
            options,
            given: url.to_owned(),
            lost: AtomicBool::new(false),
        };
        Ok((sink, reader))
    }

    /// The URL, as given.
    pub fn url(&self) -> &str {
        &self.given
    }

    /// One request about the open file, answered or failed for good.
    fn request(&self, what: &str, build: impl Fn(proto::StreamId) -> Vec<u8>) -> io::Result<()> {
        let conn = self
            .conn
            .as_ref()
            .ok_or_else(|| io::Error::other("the file is closed"))?;
        match call(conn, &self.url, &self.options, build) {
            Ok(_) => Ok(()),
            Err(Failure::Retry(e) | Failure::Lost(e) | Failure::GivenUp(e) | Failure::Fatal(e)) => {
                if conn.is_broken() {
                    self.lost.store(true, Ordering::Relaxed);
                }
                Err(io::Error::new(
                    e.kind(),
                    format!("{what} {}: {e}", self.url.display()),
                ))
            }
            Err(Failure::Redirect(to)) => Err(io::Error::other(format!(
                "{what} {}: redirected to {} with the file open",
                self.url.display(),
                to.display()
            ))),
        }
    }
}

impl WriteAt for XrootdSink {
    fn write_all_at(&mut self, offset: FileOffset, buf: &[u8]) -> io::Result<()> {
        let mut at = offset.get();
        for chunk in buf.chunks(MAX_WRITE) {
            let fh = self.fh;
            self.request("writing to", |sid| proto::write(sid, fh, at, chunk))?;
            at += chunk.len() as u64;
        }
        Ok(())
    }

    /// Nothing is buffered here: every write was sent.
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }

    fn sync(&mut self) -> io::Result<()> {
        let fh = self.fh;
        self.request("syncing", |sid| proto::sync(sid, fh))
    }

    /// `kXR_close`, its answer waited for: a server may settle the file
    /// (its size, its replicas, its checksum) only then. After a request
    /// that failed with the connection lost, which was an error then,
    /// there is nothing to close: the server closed the file with the
    /// connection.
    fn close(&mut self) -> io::Result<()> {
        if self.lost.load(Ordering::Relaxed) {
            if let Some(conn) = self.conn.take() {
                conn.shutdown();
            }
            return Ok(());
        }
        let fh = self.fh;
        let closed = self.request("closing", |sid| proto::close(sid, fh));
        if let Some(conn) = self.conn.take() {
            conn.shutdown();
        }
        closed
    }

    /// `kXR_truncate`: the file is `len` bytes long on the server.
    fn set_len(&mut self, len: u64) -> io::Result<()> {
        let fh = self.fh;
        self.request("truncating", |sid| proto::truncate(sid, fh, len))
    }
}

/// What an update reads the file with: the handle it writes with, opened
/// for update. A read that fails is not tried again on another
/// connection, where the file is not open for this update.
pub(crate) struct UpdateReader {
    conn: Arc<Connection>,
    fh: FileHandle,
    /// The size of the file when it was opened: an update reads what was
    /// there.
    len: u64,
    url: Url,
    options: XrootdOptions,
}

impl core::fmt::Debug for UpdateReader {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("UpdateReader")
            .field("url", &self.url.display())
            .field("len", &self.len)
            .finish_non_exhaustive()
    }
}

impl ReadAt for UpdateReader {
    fn len(&self) -> io::Result<u64> {
        Ok(self.len)
    }

    fn read_at(&self, range: Range<FileOffset>) -> io::Result<Bytes> {
        let mut out = self.read_ranges(std::slice::from_ref(&range))?;
        out.pop().ok_or_else(|| io::Error::other("no bytes read"))
    }

    fn read_ranges(&self, ranges: &[Range<FileOffset>]) -> io::Result<Vec<Bytes>> {
        let rs = check_ranges(ranges, self.len)?;
        let plan = Plan::new(&rs);
        if plan.ops.is_empty() {
            return Ok(vec![Bytes::new(); rs.len()]);
        }
        let mut results = vec![None; plan.ops.len()];
        let open = (&*self.conn, self.fh, &self.url);
        run_ops(open, &self.options, &plan.ops, &mut results).map_err(|f| match f {
            Failure::Retry(e) | Failure::Lost(e) | Failure::GivenUp(e) | Failure::Fatal(e) => {
                io::Error::new(
                    e.kind(),
                    format!("reading {} to update it: {e}", self.url.display()),
                )
            }
            Failure::Redirect(to) => io::Error::other(format!(
                "reading {} to update it: redirected to {} with the file open",
                self.url.display(),
                to.display()
            )),
        })?;
        let results = results
            .into_iter()
            .map(|r| r.ok_or_else(|| io::Error::other("a read was not done")))
            .collect::<io::Result<Vec<_>>>()?;
        plan.assemble(&results)
    }
}
