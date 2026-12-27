//! Bytes fetched before they are decoded: a batch, whatever its columns, takes
//! one request, not one for each ([`at_once`]). Async reads decode from the
//! same [`Prefetched`].

use core::fmt;
use core::ops::Range;
use std::collections::BTreeMap;
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use bytes::Bytes;
use rhizoid_source::{FileOffset, ReadAt};

use super::{Request, SyncReadable};
use crate::core::error::{Context, Error, Result};

/// The bytes fetched for one read, served to the sync decoders as a
/// [`ReadAt`].
pub(crate) struct Prefetched {
    chunks: Mutex<Chunks>,
    rest: Rest,
}

/// Bytes of a file, by where they start. None are inside others: so the
/// later one starts, the later it ends, and only the last to start at or
/// before a range can hold it.
#[derive(Default)]
struct Chunks(BTreeMap<u64, Bytes>);

impl Chunks {
    fn insert(&mut self, start: u64, bytes: Bytes) {
        let end = start.saturating_add(bytes.len() as u64);
        if self.find(start, end).is_some() {
            return;
        }
        while let Some((&at, inside)) = self.0.range(start..).next()
            && at.saturating_add(inside.len() as u64) <= end
        {
            self.0.remove(&at);
        }
        self.0.insert(start, bytes);
    }

    fn find(&self, start: u64, end: u64) -> Option<Bytes> {
        let (at, bytes) = self.0.range(..=start).next_back()?;
        let from = usize::try_from(start - at).ok()?;
        let to = usize::try_from(end.checked_sub(*at)?).ok()?;
        (from <= to && to <= bytes.len()).then(|| bytes.slice(from..to))
    }
}

/// What a request for bytes not fetched gets.
enum Rest {
    /// Those bytes, from the source.
    Source {
        source: Arc<dyn ReadAt>,
        /// The calls to its `read_ranges` so far.
        requests: AtomicU64,
    },
    /// An error, the source being async. The request is remembered (the
    /// first one only: later requests of an abandoned run may come from an
    /// error path).
    #[cfg(feature = "async")]
    Missing {
        len: u64,
        missing: Mutex<Option<Vec<Range<FileOffset>>>>,
    },
}

impl fmt::Debug for Prefetched {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Prefetched").finish_non_exhaustive()
    }
}

/// The error of a source that answers another number of ranges than asked.
fn miscounted(answered: usize, asked: usize) -> io::Error {
    io::Error::other(format!("the source answered {answered} ranges for {asked}"))
}

impl Prefetched {
    /// Nothing yet, of a source that gives what is not fetched when it is
    /// asked for.
    fn of(source: Arc<dyn ReadAt>) -> Self {
        Self {
            chunks: Mutex::default(),
            rest: Rest::Source {
                source,
                requests: AtomicU64::new(0),
            },
        }
    }

    /// Nothing yet, of an async source of `len` bytes.
    #[cfg(feature = "async")]
    pub(crate) fn new(len: u64) -> Self {
        Self {
            chunks: Mutex::default(),
            rest: Rest::Missing {
                len,
                missing: Mutex::new(None),
            },
        }
    }

    /// Adds the answer to a fetch of `ranges`, checking its shape.
    pub(crate) fn insert(&self, ranges: &[Range<FileOffset>], bytes: Vec<Bytes>) -> Result<()> {
        if bytes.len() != ranges.len() {
            return Err(miscounted(bytes.len(), ranges.len()).into());
        }
        let mut chunks = self.chunks.lock().unwrap_or_else(PoisonError::into_inner);
        for (r, b) in ranges.iter().zip(bytes) {
            let (start, end) = (r.start.get(), r.end.get());
            if u64::try_from(b.len()).ok() != Some(end.saturating_sub(start)) {
                // Of the source, not of the file: no damage to recover from.
                let message = format!("the source answered {} bytes for {start}..{end}", b.len());
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, message).into());
            }
            chunks.insert(start, b);
        }
        Ok(())
    }

    /// The calls to the source's `read_ranges` for what was not fetched.
    fn requests(&self) -> u64 {
        match &self.rest {
            Rest::Source { requests, .. } => requests.load(Ordering::Relaxed),
            #[cfg(feature = "async")]
            Rest::Missing { .. } => 0,
        }
    }

    /// The missing ranges of the first request that could not be served.
    #[cfg(feature = "async")]
    pub(crate) fn take_missing(&self) -> Option<Vec<Range<FileOffset>>> {
        match &self.rest {
            Rest::Source { .. } => None,
            Rest::Missing { missing, .. } => missing
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take(),
        }
    }

    /// The ranges to fetch before what gave `out` is run again, if it is for
    /// want of them. Columns read at once are all tried: what one missed is
    /// of no use if one before it failed for another reason.
    #[cfg(feature = "async")]
    pub(crate) fn missing_for<T>(&self, out: &Result<T>) -> Option<Vec<Range<FileOffset>>> {
        let missing = self.take_missing();
        match out {
            Err(e) if !is_miss(e) => None,
            _ => missing,
        }
    }

    fn find(&self, r: &Range<FileOffset>) -> Option<Bytes> {
        let chunks = self.chunks.lock().unwrap_or_else(PoisonError::into_inner);
        chunks.find(r.start.get(), r.end.get())
    }
}

/// Whether `r` can be read of `len` bytes.
#[cfg(feature = "async")]
fn check(r: &Range<FileOffset>, len: u64) -> io::Result<()> {
    if r.start > r.end {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("inverted range {}..{}", r.start.get(), r.end.get()),
        ));
    }
    if r.end.get() > len {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            format!(
                "range {}..{} past the end ({len} bytes)",
                r.start.get(),
                r.end.get(),
            ),
        ));
    }
    Ok(())
}

/// Whether `e` is that of bytes not fetched yet ([`miss`]).
#[cfg(feature = "async")]
fn is_miss(e: &Error) -> bool {
    let source = std::error::Error::source(e).and_then(|s| s.downcast_ref::<io::Error>());
    source.is_some_and(|s| s.kind() == io::ErrorKind::WouldBlock)
}

#[cfg(feature = "async")]
fn miss(
    missing: &Mutex<Option<Vec<Range<FileOffset>>>>,
    ranges: Vec<Range<FileOffset>>,
) -> io::Error {
    let mut m = missing.lock().unwrap_or_else(PoisonError::into_inner);
    if m.is_none() {
        *m = Some(ranges);
    }
    io::Error::new(io::ErrorKind::WouldBlock, "bytes not fetched yet")
}

impl ReadAt for Prefetched {
    fn len(&self) -> io::Result<u64> {
        match &self.rest {
            Rest::Source { source, .. } => source.len(),
            #[cfg(feature = "async")]
            Rest::Missing { len, .. } => Ok(*len),
        }
    }

    fn read_at(&self, range: Range<FileOffset>) -> io::Result<Bytes> {
        #[cfg(feature = "async")]
        if let Rest::Missing { len, .. } = &self.rest {
            check(&range, *len)?;
            // No fetch would bring these: asked for, they would stay missing.
            if range.is_empty() {
                return Ok(Bytes::new());
            }
        }
        if let Some(b) = self.find(&range) {
            return Ok(b);
        }
        match &self.rest {
            Rest::Source { source, .. } => source.read_at(range),
            #[cfg(feature = "async")]
            Rest::Missing { missing, .. } => Err(miss(missing, vec![range])),
        }
    }

    fn read_ranges(&self, ranges: &[Range<FileOffset>]) -> io::Result<Vec<Bytes>> {
        let mut found = Vec::with_capacity(ranges.len());
        let mut left = Vec::new();
        for r in ranges {
            #[cfg(feature = "async")]
            if let Rest::Missing { len, .. } = &self.rest {
                check(r, *len)?;
                if r.is_empty() {
                    found.push(Some(Bytes::new()));
                    continue;
                }
            }
            let b = self.find(r);
            if b.is_none() {
                left.push(r.clone());
            }
            found.push(b);
        }
        let more = match &self.rest {
            _ if left.is_empty() => Vec::new(),
            Rest::Source { source, requests } => {
                requests.fetch_add(1, Ordering::Relaxed);
                source.read_ranges(&left)?
            }
            #[cfg(feature = "async")]
            Rest::Missing { missing, .. } => return Err(miss(missing, left)),
        };
        let answered = more.len();
        if answered != left.len() {
            return Err(miscounted(answered, left.len()));
        }
        let mut more = more.into_iter();
        Ok(found
            .into_iter()
            .filter_map(|b| b.or_else(|| more.next()))
            .collect())
    }
}

/// `ranges` but for those past the end of a file of `len` bytes. A plan
/// names what a read may need: fetching all of it must not fail on a part
/// that turns out not to be. One that is needed fails when it is read.
pub(crate) fn within(mut ranges: Vec<Range<FileOffset>>, len: u64) -> Vec<Range<FileOffset>> {
    ranges.retain(|r| r.end.get() <= len);
    ranges
}

/// Sorted, without empty ranges, those that overlap made one: whatever a
/// damaged file says, no byte of it is fetched twice.
pub(crate) fn normalize(mut ranges: Vec<Range<FileOffset>>) -> Vec<Range<FileOffset>> {
    ranges.retain(|r| r.start < r.end);
    ranges.sort_by_key(|r| (r.start, r.end));
    ranges.dedup_by(|next, r| {
        let overlap = next.start < r.end;
        if overlap {
            r.end = r.end.max(next.end);
        }
        overlap
    });
    ranges
}

/// The most steps a plan is followed for: each reads again what the ones
/// before it did. The items of collections nested deeper are fetched as they
/// are read, a request each.
const MAX_STEPS: usize = 8;

/// Reads `columns` over `runs` with `read`, from a handle that has the bytes
/// their plan names: fetched before, in one `read_ranges` call for each of
/// its steps, and held until `read` returns. What the plan does not name,
/// `read` fetches as it asks for it. The columns of a file on a local disk
/// are read as they are.
pub(super) fn at_once<H: SyncReadable, T>(
    handle: &H,
    columns: &[Request],
    runs: &[Range<u64>],
    read: impl FnOnce(&H) -> Result<T>,
) -> Result<T> {
    let Some(source) = handle.batch_source() else {
        return read(handle);
    };
    let store = Arc::new(Prefetched::of(Arc::clone(&source)));
    let fetched = handle.with_source(Arc::clone(&store) as _);
    for step in 0..MAX_STEPS {
        let plans = columns.iter().filter_map(|c| {
            let plan = fetched.plan_step(&c.name, c.wanted, runs, step);
            plan.transpose()
        });
        let plans = plans.collect::<Result<Vec<_>>>()?;
        if plans.is_empty() {
            break;
        }
        let mut ranges = within(plans.concat(), handle.file_().len());
        ranges.retain(|r| store.find(r).is_none());
        let ranges = normalize(ranges);
        if !ranges.is_empty() {
            handle.count_requests(1);
            source
                .read_ranges(&ranges)
                .map_err(Error::from)
                .and_then(|bytes| store.insert(&ranges, bytes))
                .map_err(|e| e.with_context(Context::Key(handle.path_().to_owned())))?;
        }
    }
    let out = read(&fetched);
    handle.count_requests(store.requests());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(a: u64, b: u64) -> Range<FileOffset> {
        FileOffset::new(a)..FileOffset::new(b)
    }

    #[cfg(feature = "async")]
    #[test]
    fn prefetched_serves_fetched_bytes_and_remembers_the_first_miss() {
        let p = Prefetched::new(100);
        p.insert(&[at(10, 20)], vec![Bytes::from(vec![7_u8; 10])])
            .expect("insert");
        assert_eq!(p.read_at(at(12, 15)).expect("inside").len(), 3);
        assert!(
            p.read_ranges(&[at(10, 20), at(30, 40), at(50, 60)])
                .is_err()
        );
        assert!(p.read_at(at(0, 5)).is_err());
        assert_eq!(p.take_missing(), Some(vec![at(30, 40), at(50, 60)]));
        assert_eq!(p.take_missing(), None);
        // Of what is run again: nothing, for an error of another kind.
        let missed = |out| {
            p.read_at(at(0, 5)).expect_err("not fetched");
            p.missing_for::<()>(&out)
        };
        let miss = p.read_at(at(0, 5)).map(drop).map_err(Error::from);
        let miss = miss.map_err(|e| e.with_context(Context::Key("k".into())));
        assert_eq!(missed(miss), Some(vec![at(0, 5)]));
        assert_eq!(missed(Ok(())), Some(vec![at(0, 5)]));
        assert_eq!(missed(Err(Error::malformed("damaged"))), None);
        let other = Error::from(io::Error::other("lost"));
        assert_eq!(missed(Err(other)), None);
        // Past the end is an error of the read itself, not a miss.
        assert_eq!(
            p.read_at(at(90, 110)).expect_err("eof").kind(),
            io::ErrorKind::UnexpectedEof
        );
        assert_eq!(p.take_missing(), None);
        assert!(
            p.insert(&[at(0, 4)], vec![Bytes::from_static(b"ab")])
                .is_err()
        );
    }

    /// An empty range reads as no bytes, fetched or not; an inverted
    /// one is refused as such, not taken for bytes not fetched yet.
    #[cfg(feature = "async")]
    #[test]
    fn prefetched_reads_empty_ranges_and_refuses_inverted_ones() {
        let p = Prefetched::new(100);
        p.insert(&[at(10, 20)], vec![Bytes::from(vec![7_u8; 10])])
            .expect("insert");
        for empty in [at(12, 12), at(50, 50), at(100, 100)] {
            assert_eq!(p.read_at(empty.clone()).expect("empty").len(), 0);
            let read = p.read_ranges(&[empty, at(10, 12)]).expect("empty");
            assert_eq!(read, [&[][..], &[7, 7]]);
        }
        assert_eq!(p.take_missing(), None);
        assert_eq!(
            p.read_at(at(15, 12)).expect_err("inverted").kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(p.take_missing(), None);
    }

    /// A range is found in any chunk that holds it, whatever smaller ones are
    /// beside it, or were there first.
    #[test]
    fn a_range_is_found_in_the_chunk_that_holds_it() {
        let chunk = |r: Range<u8>| (u64::from(r.start), r.collect::<Bytes>());
        for order in [[0, 1, 2, 3], [3, 2, 1, 0], [1, 0, 3, 2]] {
            let all = [chunk(10..60), chunk(20..30), chunk(10..15), chunk(50..80)];
            let mut chunks = Chunks::default();
            for i in order {
                let (start, bytes) = all[i].clone();
                chunks.insert(start, bytes);
            }
            assert_eq!(chunks.0.len(), 2, "{order:?}");
            let found = |a, b| chunks.find(a, b).map(|b| b.to_vec());
            assert_eq!(found(25, 45), Some((25..45).collect()));
            assert_eq!(found(10, 60), Some((10..60).collect()));
            assert_eq!(found(55, 80), Some((55..80).collect()));
            assert_eq!(found(40, 61), None);
            assert_eq!(found(9, 12), None);
            assert_eq!(found(80, 81), None);
        }
    }

    #[test]
    fn normalize_drops_empty_ranges_and_duplicates() {
        assert_eq!(
            normalize(vec![at(5, 9), at(3, 3), at(1, 2), at(5, 9), at(7, 6)]),
            [at(1, 2), at(5, 9)]
        );
    }

    /// Ranges that overlap are fetched as one, those that touch are not.
    #[test]
    fn normalize_joins_ranges_that_overlap() {
        assert_eq!(
            normalize(vec![at(5, 9), at(8, 12), at(0, 4), at(1, 2), at(12, 13)]),
            [at(0, 4), at(5, 12), at(12, 13)]
        );
        assert_eq!(within(vec![at(0, 9), at(5, 11), at(9, 10)], 10).len(), 2);
    }

    /// What is not fetched is asked of the source, and that alone, in the
    /// order asked; what the source refuses is its error.
    #[test]
    fn what_is_not_fetched_comes_from_the_source() {
        let counted = Arc::new(crate::io::Counted::new((0..100).collect::<Vec<u8>>()));
        let p = Prefetched::of(Arc::clone(&counted) as _);
        let fetched = Bytes::from((10..20).collect::<Vec<u8>>());
        p.insert(&[at(10, 20)], vec![fetched]).expect("insert");
        let got = p.read_ranges(&[at(30, 32), at(12, 14), at(40, 41)]);
        assert_eq!(got.expect("read"), [&[30, 31][..], &[12, 13], &[40]]);
        assert_eq!(p.requests(), 1);
        assert_eq!((counted.stats().ranges, counted.stats().bytes), (2, 3));
        p.read_ranges(&[at(11, 20)]).expect("fetched");
        assert_eq!(p.read_at(at(18, 20)).expect("fetched"), &[18, 19][..]);
        assert_eq!((p.requests(), counted.stats().calls), (1, 1));
        // One that ends past what was fetched is read whole.
        assert_eq!(p.read_at(at(18, 22)).expect("read").len(), 4);
        assert_eq!(p.len().expect("len"), 100);
        let past = p.read_ranges(&[at(90, 110)]).expect_err("eof");
        assert_eq!(past.kind(), io::ErrorKind::UnexpectedEof);
    }

    /// A source that answers fewer ranges than asked is an error.
    #[test]
    fn a_source_that_miscounts_is_an_error() {
        struct Short;
        impl ReadAt for Short {
            fn len(&self) -> io::Result<u64> {
                Ok(10)
            }
            fn read_at(&self, _: Range<FileOffset>) -> io::Result<Bytes> {
                Ok(Bytes::new())
            }
            fn read_ranges(&self, _: &[Range<FileOffset>]) -> io::Result<Vec<Bytes>> {
                Ok(vec![Bytes::new()])
            }
        }
        let p = Prefetched::of(Arc::new(Short));
        let e = p
            .read_ranges(&[at(0, 1), at(2, 3)])
            .expect_err("one of two");
        assert_eq!(e.to_string(), "the source answered 1 ranges for 2");
        let e = p.insert(&[at(0, 1)], Vec::new()).expect_err("none of one");
        assert_eq!(e.to_string(), "the source answered 0 ranges for 1");
    }
}
