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
/// use rhizoid_io::io::{HttpOptions, HttpPool, HttpSink};
/// use rhizoid_io::objects::Named;
/// use rhizoid_io::{FileWriter, WriteOptions};
///
/// let url = "https://storage.example.org/store/user/run.root";
/// let sink = HttpSink::new(url, HttpPool::new()?, HttpOptions::default());
/// let file = FileWriter::to_sink(Box::new(sink), "run.root", WriteOptions::new())?;
/// file.put("note", &Named::new("note", "sent with one PUT"))?;
/// file.finish()?;      // sent here
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
///
/// What every request must carry, such as an `Authorization` header with a
/// token, is set on the client of the [`HttpPool`] given to
/// [`new`](Self::new). A `PUT` puts the same bytes at the same place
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
    /// A sink for the file at `url`, sent through `pool` with `options`
    /// (its retries and their backoff). Give it to
    /// [`FileWriter::to_sink`](crate::FileWriter::to_sink), whose `finish`
    /// sends the file.
    pub fn new(url: impl Into<String>, pool: HttpPool, options: HttpOptions) -> Self {
        Self {
            url: url.into(),
            pool,
            options,
            data: Vec::new(),
        }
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
