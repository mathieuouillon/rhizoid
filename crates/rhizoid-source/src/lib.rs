//! Byte-source traits for the **rhizoid** ROOT ecosystem.
//!
//! # Overview
//!
//! This crate defines how rhizoid moves bytes: positioned reads ([`ReadAt`],
//! [`AsyncReadAt`], [`LocalAsyncReadAt`]) and positioned writes ([`WriteAt`]),
//! all addressed by a [`FileOffset`]. It knows nothing about the ROOT format.
//!
//! It is small, and stays at 1.x, so that anyone writing a source (a
//! storage system, a test double, a cache) can depend on it alone, without
//! depending on `rhizoid-io`. A sink that files are updated in needs
//! [`WriteAt::sync`] and [`WriteAt::set_len`], which are `Unsupported` by
//! default; [`WriteAt::close`] is called once, last, when a file is
//! finished or its writing is aborted.
//!
//! # Usage
//!
//! Not on crates.io yet: depend on the tag of a release.
//!
//! ```toml
//! [dependencies]
//! rhizoid-source = { git = "https://github.com/mathieuouillon/rhizoid", tag = "v2.0.0" }
//! ```
//!
//! # Example
//!
//! ```
//! use rhizoid_source::{FileOffset, ReadAt};
//!
//! let data: Vec<u8> = b"root and more".to_vec();
//! let bytes = data.read_at(FileOffset::new(0)..FileOffset::new(4))?;
//! assert_eq!(&bytes[..], b"root");
//! # Ok::<(), std::io::Error>(())
//! ```

use core::fmt;
use std::io;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

#[doc(hidden)]
pub mod requests;

pub use bytes::Bytes;
pub use futures_core::future::{BoxFuture, LocalBoxFuture};

/// A position in a ROOT file, in bytes from the start.
///
/// Whether it is stored in 4 or 8 bytes on disk is decided when a record is
/// encoded, never by the caller.
#[doc(alias = "fSeekKey")]
#[doc(alias = "Long64_t")]
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)] // no Default: no offset is "obvious"
pub struct FileOffset(u64);

impl FileOffset {
    /// Offset of the first record of every file ROOT writes.
    #[doc(alias = "kBEGIN")]
    pub const BEGIN: Self = Self(100);

    /// Past this offset, records use 8-byte offsets (ROOT's `kStartBigFile`).
    #[doc(alias = "kStartBigFile")]
    pub const START_BIG_FILE: Self = Self(2_000_000_000);

    /// Creates an offset.
    #[must_use]
    pub const fn new(bytes: u64) -> Self {
        Self(bytes)
    }

    /// Returns the offset as a number of bytes.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }

    /// Returns `self + len`, or `None` on overflow.
    #[must_use]
    pub const fn checked_add(self, len: u64) -> Option<Self> {
        match self.0.checked_add(len) {
            Some(v) => Some(Self(v)),
            None => None,
        }
    }

    /// Returns `true` if a record at this position must use 8-byte offsets.
    #[must_use]
    pub const fn is_large(self) -> bool {
        self.0 > Self::START_BIG_FILE.0
    }
}

impl fmt::Display for FileOffset {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:#x}", self.0)
    }
}

impl From<FileOffset> for u64 {
    fn from(o: FileOffset) -> u64 {
        o.0
    }
}

/// Converts a byte range to `usize` bounds, failing cleanly on 32-bit targets.
fn usize_range(range: &Range<FileOffset>) -> io::Result<Range<usize>> {
    let start = usize::try_from(range.start.get()).map_err(|_| io::ErrorKind::InvalidInput)?;
    let end = usize::try_from(range.end.get()).map_err(|_| io::ErrorKind::InvalidInput)?;
    if start > end {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("inverted range {start}..{end}"),
        ));
    }
    Ok(start..end)
}

/// Synchronous positioned reads, shared between threads.
///
/// Reads take `&self`, so one source can serve many threads at once, as
/// `std::os::unix::fs::FileExt::read_at` does.
pub trait ReadAt: Send + Sync {
    /// Returns the total length of the source in bytes.
    ///
    /// # Errors
    ///
    /// Any I/O error of the underlying source.
    fn len(&self) -> io::Result<u64>;

    /// Returns `true` if the source has no bytes.
    ///
    /// # Errors
    ///
    /// Any I/O error of the underlying source.
    fn is_empty(&self) -> io::Result<bool> {
        Ok(self.len()? == 0)
    }

    /// Reads exactly the bytes in `range`.
    ///
    /// # Errors
    ///
    /// `UnexpectedEof` if the range extends past the end of the source, and
    /// any I/O error of the underlying source.
    fn read_at(&self, range: Range<FileOffset>) -> io::Result<Bytes>;

    /// Reads several ranges (a vector read). The default reads them one after
    /// another; remote sources override it with a batched request.
    ///
    /// # Errors
    ///
    /// The first error of any range.
    fn read_ranges(&self, ranges: &[Range<FileOffset>]) -> io::Result<Vec<Bytes>> {
        ranges.iter().map(|r| self.read_at(r.clone())).collect()
    }
}

fn slice_range(data: &[u8], range: &Range<FileOffset>) -> io::Result<Bytes> {
    let r = usize_range(range)?;
    data.get(r.clone())
        .map(Bytes::copy_from_slice)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!(
                    "range {}..{} past the end ({} bytes)",
                    r.start,
                    r.end,
                    data.len()
                ),
            )
        })
}

impl ReadAt for Bytes {
    fn len(&self) -> io::Result<u64> {
        u64::try_from(Bytes::len(self)).map_err(|_| io::ErrorKind::InvalidData.into())
    }
    fn read_at(&self, range: Range<FileOffset>) -> io::Result<Bytes> {
        let r = usize_range(&range)?;
        if r.end > Bytes::len(self) {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!(
                    "range {}..{} past the end ({} bytes)",
                    r.start,
                    r.end,
                    Bytes::len(self)
                ),
            ));
        }
        Ok(self.slice(r))
    }
}

impl ReadAt for Vec<u8> {
    fn len(&self) -> io::Result<u64> {
        u64::try_from(Vec::len(self)).map_err(|_| io::ErrorKind::InvalidData.into())
    }
    fn read_at(&self, range: Range<FileOffset>) -> io::Result<Bytes> {
        slice_range(self, &range)
    }
}

impl ReadAt for std::fs::File {
    fn len(&self) -> io::Result<u64> {
        Ok(self.metadata()?.len())
    }

    fn read_at(&self, range: Range<FileOffset>) -> io::Result<Bytes> {
        let r = usize_range(&range)?;
        let n = r.end - r.start;
        // A large request is checked against the file before memory is
        // asked for it: the range may be a claim read from the file itself.
        if n > CHECKED_READ && range.end.get() > self.metadata()?.len() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("range {}..{} past the end", r.start, r.end),
            ));
        }
        let mut buf = Vec::new();
        buf.try_reserve_exact(n)
            .map_err(|_| io::Error::from(io::ErrorKind::OutOfMemory))?;
        buf.resize(n, 0);
        read_exact_at(self, &mut buf, range.start.get())?;
        Ok(Bytes::from(buf))
    }
}

/// Reads of a file larger than this are checked against its length first.
const CHECKED_READ: usize = 1 << 20;

#[cfg(unix)]
fn read_exact_at(file: &std::fs::File, buf: &mut [u8], offset: u64) -> io::Result<()> {
    std::os::unix::fs::FileExt::read_exact_at(file, buf, offset)
}

#[cfg(windows)]
fn read_exact_at(file: &std::fs::File, mut buf: &mut [u8], mut offset: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        match file.seek_read(buf, offset) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => {
                buf = buf.get_mut(n..).ok_or(io::ErrorKind::InvalidData)?;
                offset += u64::try_from(n).map_err(|_| io::ErrorKind::InvalidData)?;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Elsewhere (WASI, `wasm32-unknown-unknown`), a seek and a read under a
/// lock, so concurrent reads do not interleave.
#[cfg(not(any(unix, windows)))]
static SEEK_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(not(any(unix, windows)))]
fn read_exact_at(file: &std::fs::File, buf: &mut [u8], offset: u64) -> io::Result<()> {
    use std::io::{Read as _, Seek as _};
    let _guard = SEEK_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut f = file;
    f.seek(io::SeekFrom::Start(offset))?;
    f.read_exact(buf)
}

impl<T: ReadAt + ?Sized> ReadAt for Arc<T> {
    fn len(&self) -> io::Result<u64> {
        (**self).len()
    }
    fn read_at(&self, range: Range<FileOffset>) -> io::Result<Bytes> {
        (**self).read_at(range)
    }
    fn read_ranges(&self, ranges: &[Range<FileOffset>]) -> io::Result<Vec<Bytes>> {
        (**self).read_ranges(ranges)
    }
}

impl<T: ReadAt + ?Sized> ReadAt for Box<T> {
    fn len(&self) -> io::Result<u64> {
        (**self).len()
    }
    fn read_at(&self, range: Range<FileOffset>) -> io::Result<Bytes> {
        (**self).read_at(range)
    }
    fn read_ranges(&self, ranges: &[Range<FileOffset>]) -> io::Result<Vec<Bytes>> {
        (**self).read_ranges(ranges)
    }
}

/// Asynchronous positioned reads with `Send` futures.
///
/// Methods return [`BoxFuture`] (as parquet's `AsyncFileReader` does), so the
/// trait is dyn-compatible and in-flight requests can be stored and polled by
/// hand.
pub trait AsyncReadAt: Send + Sync {
    /// Returns the total length of the source in bytes.
    fn len(&self) -> BoxFuture<'_, io::Result<u64>>;
    /// Returns `true` if the source has no bytes.
    fn is_empty(&self) -> BoxFuture<'_, io::Result<bool>> {
        Box::pin(async move { Ok(self.len().await? == 0) })
    }
    /// Reads exactly the bytes in `range`.
    fn read_at(&self, range: Range<FileOffset>) -> BoxFuture<'_, io::Result<Bytes>>;
    /// Reads several ranges. The default reads them one after another.
    fn read_ranges(&self, ranges: Vec<Range<FileOffset>>) -> BoxFuture<'_, io::Result<Vec<Bytes>>> {
        Box::pin(async move {
            let mut out = Vec::with_capacity(ranges.len());
            for r in ranges {
                out.push(self.read_at(r).await?);
            }
            Ok(out)
        })
    }
}

/// [`AsyncReadAt`] without the `Send` bound, for single-threaded runtimes and
/// browser `fetch`.
pub trait LocalAsyncReadAt {
    /// Returns the total length of the source in bytes.
    fn len(&self) -> LocalBoxFuture<'_, io::Result<u64>>;
    /// Returns `true` if the source has no bytes.
    fn is_empty(&self) -> LocalBoxFuture<'_, io::Result<bool>> {
        Box::pin(async move { Ok(self.len().await? == 0) })
    }
    /// Reads exactly the bytes in `range`.
    fn read_at(&self, range: Range<FileOffset>) -> LocalBoxFuture<'_, io::Result<Bytes>>;
    /// Reads several ranges. The default reads them one after another.
    fn read_ranges(
        &self,
        ranges: Vec<Range<FileOffset>>,
    ) -> LocalBoxFuture<'_, io::Result<Vec<Bytes>>> {
        Box::pin(async move {
            let mut out = Vec::with_capacity(ranges.len());
            for r in ranges {
                out.push(self.read_at(r).await?);
            }
            Ok(out)
        })
    }
}

macro_rules! ready_in_memory {
    ($t:ty) => {
        impl AsyncReadAt for $t {
            fn len(&self) -> BoxFuture<'_, io::Result<u64>> {
                Box::pin(core::future::ready(ReadAt::len(self)))
            }
            fn read_at(&self, range: Range<FileOffset>) -> BoxFuture<'_, io::Result<Bytes>> {
                Box::pin(core::future::ready(ReadAt::read_at(self, range)))
            }
            fn read_ranges(
                &self,
                ranges: Vec<Range<FileOffset>>,
            ) -> BoxFuture<'_, io::Result<Vec<Bytes>>> {
                Box::pin(core::future::ready(ReadAt::read_ranges(self, &ranges)))
            }
        }

        impl LocalAsyncReadAt for $t {
            fn len(&self) -> LocalBoxFuture<'_, io::Result<u64>> {
                Box::pin(core::future::ready(ReadAt::len(self)))
            }
            fn read_at(&self, range: Range<FileOffset>) -> LocalBoxFuture<'_, io::Result<Bytes>> {
                Box::pin(core::future::ready(ReadAt::read_at(self, range)))
            }
            fn read_ranges(
                &self,
                ranges: Vec<Range<FileOffset>>,
            ) -> LocalBoxFuture<'_, io::Result<Vec<Bytes>>> {
                Box::pin(core::future::ready(ReadAt::read_ranges(self, &ranges)))
            }
        }
    };
}

// Bytes in memory are ready at once.
ready_in_memory!(Bytes);
ready_in_memory!(Vec<u8>);

macro_rules! forward_async {
    ($p:ident) => {
        impl<T: AsyncReadAt + ?Sized> AsyncReadAt for $p<T> {
            fn len(&self) -> BoxFuture<'_, io::Result<u64>> {
                (**self).len()
            }
            fn read_at(&self, range: Range<FileOffset>) -> BoxFuture<'_, io::Result<Bytes>> {
                (**self).read_at(range)
            }
            fn read_ranges(
                &self,
                ranges: Vec<Range<FileOffset>>,
            ) -> BoxFuture<'_, io::Result<Vec<Bytes>>> {
                (**self).read_ranges(ranges)
            }
        }

        impl<T: LocalAsyncReadAt + ?Sized> LocalAsyncReadAt for $p<T> {
            fn len(&self) -> LocalBoxFuture<'_, io::Result<u64>> {
                (**self).len()
            }
            fn read_at(&self, range: Range<FileOffset>) -> LocalBoxFuture<'_, io::Result<Bytes>> {
                (**self).read_at(range)
            }
            fn read_ranges(
                &self,
                ranges: Vec<Range<FileOffset>>,
            ) -> LocalBoxFuture<'_, io::Result<Vec<Bytes>>> {
                (**self).read_ranges(ranges)
            }
        }
    };
}

forward_async!(Arc);
forward_async!(Box);

impl<T: LocalAsyncReadAt + ?Sized> LocalAsyncReadAt for Rc<T> {
    fn len(&self) -> LocalBoxFuture<'_, io::Result<u64>> {
        (**self).len()
    }
    fn read_at(&self, range: Range<FileOffset>) -> LocalBoxFuture<'_, io::Result<Bytes>> {
        (**self).read_at(range)
    }
    fn read_ranges(
        &self,
        ranges: Vec<Range<FileOffset>>,
    ) -> LocalBoxFuture<'_, io::Result<Vec<Bytes>>> {
        (**self).read_ranges(ranges)
    }
}

/// Positioned writes.
pub trait WriteAt: Send {
    /// Writes all of `buf` at `offset`, extending the sink if needed.
    ///
    /// # Errors
    ///
    /// Any I/O error of the underlying sink.
    fn write_all_at(&mut self, offset: FileOffset, buf: &[u8]) -> io::Result<()>;

    /// Flushes buffered data to the operating system.
    ///
    /// # Errors
    ///
    /// Any I/O error of the underlying sink.
    fn flush(&mut self) -> io::Result<()>;

    /// Durability barrier: every earlier write is on stable storage when this
    /// returns. Update mode refuses sinks that do not support it, because its
    /// commit protocol depends on it.
    ///
    /// # Errors
    ///
    /// `Unsupported` by default; any I/O error of the underlying sink.
    fn sync(&mut self) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    /// Ends the writing of a file: a sink that holds a file open on a
    /// server closes it, and says whether the server took it. Writers
    /// call it once, last: after `sync` for a file that is complete, and
    /// when the writing is aborted (an update undone, a new file left
    /// unfinished). The sink is not written to afterwards.
    ///
    /// # Errors
    ///
    /// Any I/O error of the underlying sink. Nothing to do, and `Ok`, by
    /// default.
    fn close(&mut self) -> io::Result<()> {
        Ok(())
    }

    /// Makes the sink `len` bytes long: what is past it goes, and a sink
    /// that is shorter is extended with zeros. Update mode needs it, to
    /// give the file its length back when an update is aborted; it calls
    /// it when it opens, with the length the file has, which changes
    /// nothing, so that a sink that cannot write into a file that exists
    /// (one that sends whole files, as an HTTP `PUT` does) is refused
    /// before anything is written.
    ///
    /// # Errors
    ///
    /// `Unsupported` by default; any I/O error of the underlying sink.
    fn set_len(&mut self, len: u64) -> io::Result<()> {
        let _ = len;
        Err(io::ErrorKind::Unsupported.into())
    }
}

impl<T: WriteAt + ?Sized> WriteAt for Box<T> {
    fn write_all_at(&mut self, offset: FileOffset, buf: &[u8]) -> io::Result<()> {
        (**self).write_all_at(offset, buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        (**self).flush()
    }
    fn sync(&mut self) -> io::Result<()> {
        (**self).sync()
    }
    fn close(&mut self) -> io::Result<()> {
        (**self).close()
    }
    fn set_len(&mut self, len: u64) -> io::Result<()> {
        (**self).set_len(len)
    }
}

impl WriteAt for Vec<u8> {
    fn write_all_at(&mut self, offset: FileOffset, buf: &[u8]) -> io::Result<()> {
        let start = usize::try_from(offset.get()).map_err(|_| io::ErrorKind::InvalidInput)?;
        let end = start
            .checked_add(buf.len())
            .ok_or(io::ErrorKind::InvalidInput)?;
        if self.len() < end {
            self.resize(end, 0);
        }
        self.get_mut(start..end)
            .ok_or(io::ErrorKind::InvalidInput)?
            .copy_from_slice(buf);
        Ok(())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
    fn sync(&mut self) -> io::Result<()> {
        Ok(())
    }
    fn set_len(&mut self, len: u64) -> io::Result<()> {
        let len = usize::try_from(len).map_err(|_| io::ErrorKind::InvalidInput)?;
        if let Some(more) = len.checked_sub(self.len()) {
            self.try_reserve(more)
                .map_err(|_| io::ErrorKind::OutOfMemory)?;
        }
        self.resize(len, 0);
        Ok(())
    }
}

impl WriteAt for std::fs::File {
    fn write_all_at(&mut self, offset: FileOffset, buf: &[u8]) -> io::Result<()> {
        write_all_at(self, buf, offset.get())
    }
    fn flush(&mut self) -> io::Result<()> {
        io::Write::flush(self)
    }
    fn sync(&mut self) -> io::Result<()> {
        self.sync_data()
    }
    fn set_len(&mut self, len: u64) -> io::Result<()> {
        std::fs::File::set_len(self, len)
    }
}

#[cfg(unix)]
fn write_all_at(file: &std::fs::File, buf: &[u8], offset: u64) -> io::Result<()> {
    std::os::unix::fs::FileExt::write_all_at(file, buf, offset)
}

#[cfg(windows)]
fn write_all_at(file: &std::fs::File, mut buf: &[u8], mut offset: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        match file.seek_write(buf, offset) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => {
                buf = buf.get(n..).ok_or(io::ErrorKind::InvalidData)?;
                offset += u64::try_from(n).map_err(|_| io::ErrorKind::InvalidData)?;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

#[cfg(not(any(unix, windows)))]
fn write_all_at(file: &std::fs::File, buf: &[u8], offset: u64) -> io::Result<()> {
    use std::io::{Seek as _, Write as _};
    let _guard = SEEK_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut f = file;
    f.seek(io::SeekFrom::Start(offset))?;
    f.write_all(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn off(n: u64) -> FileOffset {
        FileOffset::new(n)
    }

    /// A sink that says which call reached it, as its error.
    struct Calls;

    impl WriteAt for Calls {
        fn write_all_at(&mut self, _: FileOffset, _: &[u8]) -> io::Result<()> {
            Err(io::Error::other("write_all_at"))
        }
        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::other("flush"))
        }
        fn sync(&mut self) -> io::Result<()> {
            Err(io::Error::other("sync"))
        }
        fn close(&mut self) -> io::Result<()> {
            Err(io::Error::other("close"))
        }
        fn set_len(&mut self, _: u64) -> io::Result<()> {
            Err(io::Error::other("set_len"))
        }
    }

    #[test]
    fn a_boxed_sink_passes_every_call_on() {
        let mut sink: Box<dyn WriteAt> = Box::new(Calls);
        let said = |r: io::Result<()>| r.expect_err("the sink's error").to_string();
        assert_eq!(said(sink.write_all_at(off(0), b"x")), "write_all_at");
        assert_eq!(said(sink.flush()), "flush");
        assert_eq!(said(sink.sync()), "sync");
        assert_eq!(said(sink.close()), "close");
        assert_eq!(said(sink.set_len(1)), "set_len");
    }

    #[test]
    fn vec_reads_exact_ranges_and_rejects_past_end() {
        let v = b"0123456789".to_vec();
        assert_eq!(
            &ReadAt::read_at(&v, off(2)..off(5)).expect("in range")[..],
            b"234"
        );
        assert!(ReadAt::read_at(&v, off(8)..off(12)).is_err());
    }

    #[test]
    fn inverted_range_is_an_error_not_a_panic() {
        let v = b"0123".to_vec();
        assert!(ReadAt::read_at(&v, off(3)..off(1)).is_err());
    }

    #[test]
    fn vec_write_extends_and_overwrites() {
        let mut v = Vec::new();
        v.write_all_at(off(4), b"ab").expect("write");
        assert_eq!(v, b"\0\0\0\0ab");
        v.write_all_at(off(0), b"xy").expect("write");
        assert_eq!(v, b"xy\0\0ab");
    }

    #[test]
    fn large_threshold() {
        assert!(!FileOffset::START_BIG_FILE.is_large());
        assert!(off(2_000_000_001).is_large());
        assert_eq!(FileOffset::BEGIN.to_string(), "0x64");
    }

    #[test]
    fn file_round_trip() {
        let dir = std::env::temp_dir().join(format!("rhizoid-source-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("tmp dir");
        let path = dir.join("rt.bin");
        let mut f = std::fs::File::options()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(&path)
            .expect("open");
        f.write_all_at(off(3), b"hello").expect("write");
        f.sync().expect("sync");
        assert_eq!(ReadAt::len(&f).expect("len"), 8);
        assert_eq!(&f.read_at(off(3)..off(8)).expect("read")[..], b"hello");
        drop(f);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A range far past the end of a file is an error, whatever its size:
    /// nothing is allocated for bytes that are not there.
    #[test]
    fn file_reads_past_the_end_are_refused_before_allocating() {
        let dir = std::env::temp_dir().join(format!("rhizoid-source-eof-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("tmp dir");
        let path = dir.join("small.bin");
        std::fs::write(&path, b"0123456789").expect("write");
        let f = std::fs::File::open(&path).expect("open");
        for end in [11, 1 << 20, (1 << 20) + 11, 1 << 40] {
            assert_eq!(
                f.read_at(off(0)..off(end))
                    .expect_err("past the end")
                    .kind(),
                io::ErrorKind::UnexpectedEof,
                "{end}"
            );
        }
        assert_eq!(&f.read_at(off(8)..off(10)).expect("inside")[..], b"89");
        drop(f);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A large read that the file holds is served, to its last byte.
    #[test]
    fn large_file_reads_inside_the_file_are_served() {
        let dir = std::env::temp_dir().join(format!("rhizoid-source-big-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("tmp dir");
        let path = dir.join("big.bin");
        let len: usize = (2 << 20) + 3;
        let data: Vec<u8> = (0..len).map(|i| i.to_le_bytes()[0]).collect();
        std::fs::write(&path, &data).expect("write");
        let f = std::fs::File::open(&path).expect("open");
        let len = u64::try_from(len).expect("len");
        assert_eq!(&f.read_at(off(0)..off(len)).expect("all of it")[..], data);
        assert_eq!(
            f.read_at(off(1)..off(len)).expect("to the end").len(),
            data.len() - 1
        );
        assert!(f.read_at(off(0)..off(len + 1)).is_err());
        drop(f);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn file_offsets_convert_and_check() {
        assert_eq!(u64::from(off(42)), 42);
        // In hex, as ROOT's tools print offsets.
        assert_eq!(off(42).to_string(), "0x2a");
        assert_eq!(off(10).checked_add(5), Some(off(15)));
        assert_eq!(off(u64::MAX).checked_add(1), None);
        assert!(!FileOffset::BEGIN.is_large());
        // Past `kStartBigFile`, as ROOT checks it (`>`).
        assert!(!FileOffset::START_BIG_FILE.is_large());
        assert!(off(2_000_000_001).is_large());
    }

    /// Every in-memory and shared source reads like the bytes it holds.
    #[test]
    fn shared_sources_read_like_their_bytes() {
        let data: Vec<u8> = (0..=255).collect();
        let sources: Vec<(&str, Box<dyn ReadAt>)> = vec![
            ("vec", Box::new(data.clone())),
            ("bytes", Box::new(Bytes::from(data.clone()))),
            ("arc", Box::new(Arc::new(data.clone()))),
            (
                "arc dyn",
                Box::new(Arc::new(data.clone()) as Arc<dyn ReadAt>),
            ),
            (
                "box dyn",
                Box::new(Box::new(Bytes::from(data.clone())) as Box<dyn ReadAt>),
            ),
        ];
        for (name, s) in &sources {
            assert_eq!(s.len().expect("len"), 256, "{name}");
            assert!(!s.is_empty().expect("empty"), "{name}");
            assert_eq!(
                &s.read_at(off(10)..off(13)).expect("read")[..],
                [10, 11, 12],
                "{name}"
            );
            let got = s
                .read_ranges(&[off(0)..off(2), off(254)..off(256)])
                .expect("ranges");
            assert_eq!(
                got.iter().map(|b| b.to_vec()).collect::<Vec<_>>(),
                [vec![0, 1], vec![254, 255]]
            );
            assert!(
                s.read_at(off(250)..off(257)).is_err(),
                "{name}: past the end"
            );
            assert_eq!(
                s.read_at(off(7)..off(7)).expect("empty read").len(),
                0,
                "{name}"
            );
        }
        assert!(ReadAt::is_empty(&Vec::<u8>::new()).expect("empty"));
    }

    /// Polls a future that is ready at once (in-memory sources are).
    fn ready<T>(mut f: std::pin::Pin<Box<dyn Future<Output = T> + '_>>) -> T {
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        loop {
            if let std::task::Poll::Ready(v) = f.as_mut().poll(&mut cx) {
                return v;
            }
        }
    }

    #[test]
    fn async_sources_read_like_sync_ones() {
        let data: Vec<u8> = (0..100).collect();
        let sources: Vec<(&str, Box<dyn AsyncReadAt>)> = vec![
            ("vec", Box::new(data.clone())),
            ("bytes", Box::new(Bytes::from(data.clone()))),
            (
                "arc dyn",
                Box::new(Arc::new(data.clone()) as Arc<dyn AsyncReadAt>),
            ),
            (
                "box dyn",
                Box::new(Box::new(data.clone()) as Box<dyn AsyncReadAt>),
            ),
        ];
        for (name, s) in &sources {
            assert_eq!(ready(s.len()).expect("len"), 100, "{name}");
            assert!(!ready(s.is_empty()).expect("empty"), "{name}");
            assert_eq!(
                &ready(s.read_at(off(5)..off(8))).expect("read")[..],
                [5, 6, 7],
                "{name}"
            );
            let got =
                ready(s.read_ranges(vec![off(0)..off(1), off(99)..off(100)])).expect("ranges");
            assert_eq!(
                got.iter().map(|b| b.to_vec()).collect::<Vec<_>>(),
                [vec![0], vec![99]]
            );
            assert!(
                ready(s.read_at(off(90)..off(101))).is_err(),
                "{name}: past the end"
            );
        }
        // The browser's flavour: not `Send`, shared through `Rc`.
        let local: Vec<(&str, Box<dyn LocalAsyncReadAt>)> = vec![
            ("vec", Box::new(data.clone())),
            ("rc", Box::new(Rc::new(Bytes::from(data.clone())))),
            (
                "rc dyn",
                Box::new(Rc::new(data.clone()) as Rc<dyn LocalAsyncReadAt>),
            ),
            (
                "box dyn",
                Box::new(Box::new(data.clone()) as Box<dyn LocalAsyncReadAt>),
            ),
        ];
        for (name, s) in &local {
            assert_eq!(ready(s.len()).expect("len"), 100, "{name}");
            assert!(!ready(s.is_empty()).expect("empty"), "{name}");
            assert_eq!(
                &ready(s.read_at(off(98)..off(100))).expect("read")[..],
                [98, 99],
                "{name}"
            );
            let got = ready(s.read_ranges(vec![off(1)..off(3)])).expect("ranges");
            assert_eq!(got[0].to_vec(), [1, 2], "{name}");
        }
    }

    #[test]
    fn sinks_flush_and_sync() {
        struct NoSync;
        impl WriteAt for NoSync {
            fn write_all_at(&mut self, _: FileOffset, _: &[u8]) -> io::Result<()> {
                Ok(())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let mut v = Vec::new();
        v.write_all_at(off(2), b"ab").expect("write");
        v.flush().expect("flush");
        v.sync().expect("sync");
        assert_eq!(v, [0, 0, b'a', b'b']);
        WriteAt::set_len(&mut v, 3).expect("shorter");
        assert_eq!(v, [0, 0, b'a']);
        WriteAt::set_len(&mut v, 5).expect("longer");
        assert_eq!(v, [0, 0, b'a', 0, 0]);
        // A sink without a durability barrier refuses `sync`, and one that
        // cannot be cut, `set_len`.
        assert_eq!(
            NoSync.sync().expect_err("unsupported").kind(),
            io::ErrorKind::Unsupported
        );
        assert_eq!(
            NoSync.set_len(0).expect_err("unsupported").kind(),
            io::ErrorKind::Unsupported
        );
    }
}

/// The README's examples, compiled and run as doctests.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct ReadmeDoctests;
