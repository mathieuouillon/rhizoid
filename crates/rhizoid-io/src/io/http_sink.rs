//! [`HttpSink`]: a new file sent to an HTTP(S) server with one `PUT`.

use std::io;

use bytes::Bytes;
use reqwest::StatusCode;
use rhizoid_source::{FileOffset, WriteAt};

use super::http::{HttpPool, retrying};
use super::http_common::{Failure, HttpOptions, check_status, transport};

/// A new file on an HTTP(S) server that takes `PUT`: `WebDAV` storage (EOS,
/// dCache, `XrdHttp`), or any other.
///
/// The file is kept in memory while it is written, and sent whole when it
/// is finished, in one request, so the server holds the whole file or what
/// it held before. It takes its size in memory until then.
///
/// ```no_run
/// use rhizoid_io::io::HttpSink;
/// use rhizoid_io::objects::Named;
///
/// let file = HttpSink::create("https://storage.example.org/store/user/run.root")?;
/// file.put("note", &Named::new("note", "sent with one PUT"))?;
/// file.finish()?;      // sent here
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
///
/// What every request must carry, such as an `Authorization` header with a
/// token, is set on the client of the [`HttpPool`] given to
/// [`with`](Self::with). A `PUT` puts the same bytes at the same place
/// however often it is sent, so one that fails for a passing reason is
/// sent again, as the options say.
#[derive(Debug)]
pub struct HttpSink {
    url: String,
    pool: HttpPool,
    options: HttpOptions,
    data: Vec<u8>,
}

impl HttpSink {
    /// A sink for the file at `url`, with a pool of its own and the
    /// default options.
    ///
    /// # Errors
    ///
    /// If the HTTP client cannot be built.
    pub fn new(url: impl Into<String>) -> io::Result<Self> {
        Ok(Self::with(url, HttpPool::new()?, HttpOptions::default()))
    }

    /// A sink for the file at `url`, sent through `pool` with `options`
    /// (its retries and their backoff).
    pub fn with(url: impl Into<String>, pool: HttpPool, options: HttpOptions) -> Self {
        Self {
            url: url.into(),
            pool,
            options,
            data: Vec::new(),
        }
    }

    /// Starts a file at `url`, with the default options: a
    /// [`FileWriter`](crate::FileWriter) whose `finish` sends it.
    ///
    /// # Errors
    ///
    /// As [`HttpSink::new`], and
    /// [`FileWriter::to_sink`](crate::FileWriter::to_sink).
    pub fn create(url: &str) -> crate::Result<crate::FileWriter> {
        let path = url.split(['?', '#']).next().unwrap_or(url);
        let name = path.rsplit('/').next().unwrap_or_default().to_owned();
        crate::FileWriter::to_sink(Box::new(Self::new(url)?), name)
    }

    /// The URL, as given.
    pub fn url(&self) -> &str {
        &self.url
    }
}

impl WriteAt for HttpSink {
    fn write_all_at(&mut self, offset: FileOffset, buf: &[u8]) -> io::Result<()> {
        self.data.write_all_at(offset, buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }

    /// Sends the file: every write before it is on the server when this
    /// returns.
    fn sync(&mut self) -> io::Result<()> {
        // Shared with each attempt, not copied for it.
        super::http_common::check_tls(&self.url, self.pool.tls)?;
        let body = Bytes::from(std::mem::take(&mut self.data));
        let sent = retrying(&self.options, &self.url, || {
            let _permit = self.pool.acquire();
            let response = self
                .pool
                .client
                .put(&self.url)
                .body(body.clone())
                .send()
                .map_err(|e| transport(&e))?;
            let status = response.status();
            if matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
                return Err(Failure::Fatal(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("HTTP {status} for PUT {}", self.url),
                )));
            }
            check_status(status, response.headers())
        });
        // Kept: a writer may write and sync again.
        self.data = body.into();
        sent
    }
}
