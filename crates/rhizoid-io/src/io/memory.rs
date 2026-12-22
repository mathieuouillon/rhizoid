//! [`MemorySink`]: a file written into memory, and taken back as bytes.

use std::io;
use std::sync::{Arc, Mutex, PoisonError};

use rhizoid_source::{FileOffset, WriteAt};

/// A sink in memory whose bytes can be taken back.
///
/// A writer owns its sink, so a plain `Vec<u8>` given to it is gone with it.
/// This one is shared: keep a clone, and read the file from it once the
/// writer is finished. It is how a file is written where there is no
/// filesystem (a browser), and how one is written from async code: built in
/// memory, which never waits, then uploaded with the client's own `.await`.
///
/// ```
/// use rhizoid_io::io::MemorySink;
/// use rhizoid_io::objects::Named;
/// use rhizoid_io::{File, FileWriter, ReadOptions, WriteOptions};
///
/// let sink = MemorySink::new();
/// let file = FileWriter::create_in(sink.clone(), "run.root", WriteOptions::new())?;
/// file.put("note", &Named::new("note", "in memory"))?;
/// file.finish()?;
///
/// let bytes = sink.take();
/// let back: Named = File::from_source(bytes, ReadOptions::new())?.get("note")?;
/// assert_eq!(back.title(), "in memory");
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Clone, Default)]
pub struct MemorySink(Arc<Mutex<Vec<u8>>>);

impl std::fmt::Debug for MemorySink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemorySink")
            .field("bytes", &self.len())
            .finish()
    }
}

impl MemorySink {
    /// An empty sink.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Runs `body` on the bytes. A writer that panicked half way through a
    /// write leaves bytes that are still bytes, so a poisoned lock is no
    /// reason to refuse them.
    fn with<T>(&self, body: impl FnOnce(&mut Vec<u8>) -> T) -> T {
        body(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// How many bytes have been written.
    #[must_use]
    pub fn len(&self) -> usize {
        self.with(|bytes| bytes.len())
    }

    /// Whether nothing has been written.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// A copy of the bytes written so far. They are a whole file only once
    /// the writer is finished.
    #[must_use]
    pub fn to_vec(&self) -> Vec<u8> {
        self.with(|bytes| bytes.clone())
    }

    /// The bytes written so far, without a copy: the sink (and its clones)
    /// is left empty.
    #[must_use]
    pub fn take(&self) -> Vec<u8> {
        self.with(std::mem::take)
    }
}

impl WriteAt for MemorySink {
    fn write_all_at(&mut self, offset: FileOffset, buf: &[u8]) -> io::Result<()> {
        self.with(|bytes| bytes.write_all_at(offset, buf))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }

    /// Memory has nothing more durable to offer: what is written is there.
    fn sync(&mut self) -> io::Result<()> {
        Ok(())
    }

    fn set_len(&mut self, len: u64) -> io::Result<()> {
        self.with(|bytes| WriteAt::set_len(bytes, len))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(offset: u64) -> FileOffset {
        FileOffset::new(offset)
    }

    #[test]
    fn clones_share_their_bytes() {
        let sink = MemorySink::new();
        assert_eq!(sink.len(), 0);
        assert!(sink.is_empty());
        let mut writer = sink.clone();
        writer.write_all_at(at(0), b"abcdef").expect("write");
        assert!(!sink.is_empty());
        writer.write_all_at(at(2), b"XY").expect("overwrite");
        writer.write_all_at(at(8), b"z").expect("past the end");
        writer.flush().expect("flush");
        writer.sync().expect("sync");
        assert_eq!(sink.len(), 9);
        assert_eq!(sink.to_vec(), b"abXYef\0\0z");
        assert_eq!(format!("{sink:?}"), "MemorySink { bytes: 9 }");
        writer.set_len(4).expect("cut");
        assert_eq!(sink.to_vec(), b"abXY");
    }

    #[test]
    fn taking_the_bytes_empties_every_clone() {
        let sink = MemorySink::new();
        let mut writer = sink.clone();
        writer.write_all_at(at(0), b"abc").expect("write");
        assert_eq!(sink.take(), b"abc");
        assert_eq!(writer.len(), 0);
        assert_eq!(sink.to_vec(), Vec::<u8>::new());
    }
}
