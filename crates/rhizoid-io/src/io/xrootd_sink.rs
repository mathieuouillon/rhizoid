//! [`XrootdSink`]: a new file written over XRootD.

use std::io;

use rhizoid_source::{FileOffset, WriteAt};

use super::xrootd::{Connection, Failure, XrootdOptions, call, opened, retrying};
use super::xrootd_proto::{self as proto, FileHandle, MAX_CONTROL_BODY, Url};

/// The most bytes in one `kXR_write`: enough to keep requests few, small
/// enough that one never holds a connection for long.
const MAX_WRITE: usize = 8 << 20;

/// A new file on an XRootD server (`root://`, or `roots://` with the
/// `xrootd-tls` feature), written as it is produced.
///
/// The file replaces one of the same path, and its directories are made.
/// It is open on the server from the start, and is closed when the sink is
/// dropped, which the writer does when it is finished: a file left
/// unfinished stays on the server, not a file to read.
///
/// ```no_run
/// use rhizoid_io::io::XrootdSink;
/// use rhizoid_io::objects::Named;
///
/// let file = XrootdSink::create("root://storage.example.org//store/user/run.root")?;
/// file.put("note", &Named::new("note", "written over XRootD"))?;
/// file.finish()?;
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
///
/// Logins are those of [`XrootdSource`](super::XrootdSource): `unix`, or
/// a bearer token over TLS. A write that fails is not tried again on
/// another connection: the server's file is then of unknown content, and
/// the error says so. An update of a remote file is not supported: this
/// writes new files.
pub struct XrootdSink {
    /// `None` once closed.
    conn: Option<Connection>,
    fh: FileHandle,
    url: Url,
    options: XrootdOptions,
    given: String,
}

impl core::fmt::Debug for XrootdSink {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("XrootdSink")
            .field("url", &self.given)
            .finish_non_exhaustive()
    }
}

impl XrootdSink {
    /// Opens a new file at `url` with the default options.
    ///
    /// # Errors
    ///
    /// If the URL is not a `root://` URL, the server cannot be reached or
    /// logged in to, or it refuses the file.
    pub fn new(url: &str) -> io::Result<Self> {
        Self::with(url, XrootdOptions::default())
    }

    /// Opens a new file at `url` with options.
    ///
    /// # Errors
    ///
    /// As [`XrootdSink::new`].
    pub fn with(url: &str, options: XrootdOptions) -> io::Result<Self> {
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
            conn: Some(conn),
            fh,
            url: at,
            options,
            given: url.to_owned(),
        })
    }

    /// Starts a file at `url`, with the default options: a
    /// [`FileWriter`](crate::FileWriter) that writes to the server as it
    /// goes.
    ///
    /// # Errors
    ///
    /// As [`XrootdSink::new`], and
    /// [`FileWriter::to_sink`](crate::FileWriter::to_sink).
    pub fn create(url: &str) -> crate::Result<crate::FileWriter> {
        let sink = Self::new(url)?;
        let name = sink
            .url
            .path
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .to_owned();
        crate::FileWriter::to_sink(Box::new(sink), name)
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
            Err(Failure::Retry(e) | Failure::Fatal(e)) => Err(io::Error::new(
                e.kind(),
                format!("{what} {}: {e}", self.url.display()),
            )),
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
}

impl Drop for XrootdSink {
    fn drop(&mut self) {
        // A server may make the file what it is only when it is closed, so
        // the answer is waited for; there is no one to tell of an error.
        if let Some(conn) = self.conn.take() {
            let fh = self.fh;
            if let Ok(ticket) = conn.submit(MAX_CONTROL_BODY, |sid| proto::close(sid, fh)) {
                let _ = ticket.wait(self.options.timeout);
            }
            conn.shutdown();
        }
    }
}
