//! The record walker: steps from `fBEGIN` by `Nbytes`, like ROOT's recovery.

use bytes::Bytes;
use rhizoid_source::{FileOffset, ReadAt};

use super::buffer::RBuffer;
use super::directory::FreeSegment;
use super::error::{Context, Error, Result};
use super::key::KeyHeader;

/// The largest key header the walker reads in one go, and the bytes it
/// reads ahead: small records and gaps are served from one read.
const MAX_KEY_PROBE: u64 = 64 * 1024;

/// The smallest gap ROOT marks: the marker itself (a negative `Nbytes`).
const MIN_GAP: u64 = 4;

/// One step of the walk.
#[derive(Debug)]
pub(crate) enum Step {
    /// A record with a valid key header.
    Record(KeyHeader),
    /// Free space: marked by a negative `Nbytes` (ROOT), or listed in the
    /// free list without a marker (uproot's reserved space). Gaps that
    /// touch are one step.
    Gap { len: u64 },
}

/// The bytes read ahead of the walk.
struct Window {
    start: u64,
    bytes: Bytes,
}

impl Window {
    /// The `n` bytes at `at` (`at + n` is at most `end`), read with what
    /// follows them when they are not at hand.
    fn get(&mut self, source: &dyn ReadAt, at: u64, n: u64, end: u64) -> Result<Bytes> {
        let held = u64::try_from(self.bytes.len()).unwrap_or(u64::MAX);
        let inside = at >= self.start
            && at
                .checked_add(n)
                .is_some_and(|e| e <= self.start.saturating_add(held));
        if !inside {
            let stop = at.saturating_add(n.max(MAX_KEY_PROBE)).min(end);
            self.bytes = source.read_at(FileOffset::new(at)..FileOffset::new(stop))?;
            self.start = at;
        }
        let lo = usize::try_from(at - self.start).map_err(|_| Error::malformed("offset"))?;
        let hi = usize::try_from(n)
            .ok()
            .and_then(|n| lo.checked_add(n))
            .ok_or_else(|| Error::malformed("offset"))?;
        if hi > self.bytes.len() {
            return Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof).into());
        }
        Ok(self.bytes.slice(lo..hi))
    }
}

/// The free segments sorted, with those that overlap or touch merged, so
/// that the one holding an offset is found by bisection.
fn normalized(free: &[FreeSegment]) -> Vec<FreeSegment> {
    let mut sorted: Vec<FreeSegment> = free.iter().filter(|s| s.first <= s.last).copied().collect();
    sorted.sort_by_key(|s| s.first);
    let mut out: Vec<FreeSegment> = Vec::with_capacity(sorted.len());
    for s in sorted {
        match out.last_mut() {
            Some(m) if s.first.get() <= m.last.get().saturating_add(1) => {
                m.last = m.last.max(s.last);
            }
            _ => out.push(s),
        }
    }
    out
}

/// Walks every record between `begin` and `end`, skipping the free segments
/// in `free`, and hands each step to `visit` as it is found: nothing is
/// kept, so a file of any number of records walks in constant memory.
/// Stops at the first structure that cannot be decoded and returns why
/// (`Ok(Some(_))`); the steps before it were visited.
///
/// # Errors
///
/// Those of the source, which say nothing of the file, and those of `visit`,
/// which stop the walk.
pub(crate) fn walk(
    source: &dyn ReadAt,
    begin: FileOffset,
    end: FileOffset,
    free: &[FreeSegment],
    visit: &mut dyn FnMut(Step) -> Result<()>,
) -> Result<Option<Error>> {
    walk_with(source, begin, end, free, true, visit)
}

/// [`walk`], for who will write into the free space: `free`, which a damaged
/// file may say of records in use, is believed only where there is neither a
/// record nor a marker, and only if what follows is one again, or the end.
///
/// # Errors
///
/// As [`walk`].
pub(crate) fn walk_doubting(
    source: &dyn ReadAt,
    begin: FileOffset,
    end: FileOffset,
    free: &[FreeSegment],
    visit: &mut dyn FnMut(Step) -> Result<()>,
) -> Result<Option<Error>> {
    walk_with(source, begin, end, free, false, visit)
}

fn walk_with(
    source: &dyn ReadAt,
    begin: FileOffset,
    end: FileOffset,
    free: &[FreeSegment],
    trusted: bool,
    visit: &mut dyn FnMut(Step) -> Result<()>,
) -> Result<Option<Error>> {
    let free = normalized(free);
    let mut window = Window {
        start: 0,
        bytes: Bytes::new(),
    };
    // Gaps that touch are reported as one.
    let mut gap = 0u64;
    // What `gap` was before the listed space just passed, if not trusted.
    let mut before = None;
    let mut at = begin;
    let mut stopped = None;
    while at < end {
        // Free space listed in the free list may carry no marker at all.
        let i = free.partition_point(|s| s.first <= at);
        let listed = i.checked_sub(1).and_then(|i| free.get(i));
        let listed = listed.filter(|seg| at <= seg.last);
        let found = match listed {
            Some(_) if trusted => None,
            _ => Some(step(source, &mut window, at, end)),
        };
        if let Some(seg) = listed
            && found
                .as_ref()
                .is_none_or(|f| f.as_ref().is_err_and(|e| !e.source_failed()))
        {
            let stop = seg.last.get().saturating_add(1).min(end.get());
            before = (!trusted).then_some(gap);
            gap = gap.saturating_add(stop - at.get());
            at = FileOffset::new(stop);
            continue;
        }
        let Some(found) = found else { break };
        if found.is_ok() {
            before = None;
        }
        match found {
            Ok((Step::Gap { len }, _)) => {
                gap = gap.saturating_add(len);
                match at.checked_add(len) {
                    Some(next) => at = next,
                    None => break,
                }
            }
            Ok((record, len)) => {
                if gap > 0 {
                    visit(Step::Gap { len: gap })?;
                    gap = 0;
                }
                visit(record)?;
                match at.checked_add(len) {
                    Some(next) => at = next,
                    None => break,
                }
            }
            Err(e) if e.source_failed() => {
                return Err(e.reading("a record").with_context(Context::Offset(at)));
            }
            Err(e) => {
                gap = before.unwrap_or(gap);
                stopped = Some(e);
                break;
            }
        }
    }
    if gap > 0 {
        visit(Step::Gap { len: gap })?;
    }
    Ok(stopped)
}

/// [`walk`], with its steps collected.
#[cfg(test)]
pub(crate) fn walk_all(
    source: &dyn ReadAt,
    begin: FileOffset,
    end: FileOffset,
    free: &[FreeSegment],
) -> (Vec<Step>, Option<Error>) {
    let mut steps = Vec::new();
    let stopped = walk(source, begin, end, free, &mut |s| {
        steps.push(s);
        Ok(())
    });
    (steps, stopped.expect("the source does not fail"))
}

fn step(
    source: &dyn ReadAt,
    window: &mut Window,
    at: FileOffset,
    end: FileOffset,
) -> Result<(Step, u64)> {
    let room = end.get() - at.get();
    let head = window.get(source, at.get(), room.min(4), end.get())?;
    let nbytes = RBuffer::new(&head, 0).at(at).read_i32()?;
    if nbytes < 0 {
        // A gap holds at least its marker: a shorter one is not ROOT's,
        // and would make a file of markers a step for each of its bytes.
        let len = u64::from(nbytes.unsigned_abs());
        if len < MIN_GAP {
            return Err(Error::malformed(format!(
                "a free gap of {len} bytes, shorter than its marker"
            ))
            .with_context(Context::Offset(at)));
        }
        return Ok((Step::Gap { len }, len));
    }
    if nbytes == 0 {
        return Err(Error::malformed("zero Nbytes where a record was expected")
            .with_context(Context::Offset(at)));
    }
    let nbytes = u64::try_from(nbytes).map_err(|_| Error::malformed("negative Nbytes"))?;
    let probe = nbytes.min(room).min(MAX_KEY_PROBE);
    let bytes = window.get(source, at.get(), probe, end.get())?;
    let key = KeyHeader::decode(&mut RBuffer::new(&bytes, 0).at(at))?;
    if key.seek_key != at {
        return Err(
            Error::malformed(format!("key claims to be at {}", key.seek_key))
                .with_context(Context::Offset(at)),
        );
    }
    Ok((Step::Record(key), nbytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::buffer::WBuffer;
    use crate::core::key::KeyForm;
    use crate::core::time::Datime;

    fn record(at: u64, data: usize) -> Vec<u8> {
        let data_len = u32::try_from(data).expect("small");
        let k = KeyHeader::for_record(
            KeyForm::ByPosition,
            FileOffset::new(at),
            FileOffset::new(100),
            "TObjString",
            "s",
            "",
            data_len,
            data_len,
            1,
            Datime::REPRODUCIBLE,
        )
        .expect("key");
        let mut w = WBuffer::new();
        k.encode(&mut w).expect("encode");
        w.write_zeros(data);
        w.into_inner()
    }

    #[test]
    fn walks_records_marked_gaps_and_listed_free_space() {
        let mut file = vec![0u8; 100];
        let r1 = record(100, 10);
        file.extend_from_slice(&r1);
        let gap_at = file.len();
        file.extend_from_slice(&(-20i32).to_be_bytes()); // ROOT-style marked gap
        file.resize(gap_at + 20, 0);
        let free_at = file.len();
        file.resize(free_at + 50, 0); // uproot-style unmarked reserved space
        let r2_at = u64::try_from(file.len()).expect("small");
        file.extend_from_slice(&record(r2_at, 5));
        let end = FileOffset::new(u64::try_from(file.len()).expect("small"));
        let free_first = FileOffset::new(u64::try_from(free_at).expect("small"));
        let free = [FreeSegment {
            first: free_first,
            last: FileOffset::new(free_first.get() + 49),
        }];

        let (steps, err) = walk_all(&file, FileOffset::new(100), end, &free);
        assert!(err.is_none(), "{err:?}");
        let kinds: Vec<&str> = steps
            .iter()
            .map(|s| match s {
                Step::Record(_) => "R",
                Step::Gap { .. } => "G",
            })
            .collect();
        // The marked gap and the listed space touch: one gap.
        assert_eq!(kinds, ["R", "G", "R"]);

        // Doubted, the list is believed where nothing else is there...
        let doubting = |free: &[FreeSegment]| {
            let mut steps = Vec::new();
            let stopped = walk_doubting(&file, FileOffset::new(100), end, free, &mut |s| {
                steps.push(match s {
                    Step::Record(k) => (true, u64::from(k.nbytes)),
                    Step::Gap { len } => (false, len),
                });
                Ok(())
            });
            (steps, stopped.expect("the source does not fail").is_some())
        };
        let (one, two) = (r1.len() as u64, file.len() as u64 - r2_at);
        assert_eq!(
            doubting(&free),
            (vec![(true, one), (false, 70), (true, two)], false)
        );
        // ... not of a record...
        let segment = |first: u64, last: u64| FreeSegment {
            first: FileOffset::new(first),
            last: FileOffset::new(last),
        };
        assert_eq!(doubting(&[segment(100, 100 + one - 1)]).0[0], (true, one));
        // ... nor if what it says ends inside a record: the marked gap stays.
        assert_eq!(
            doubting(&[segment(free_first.get(), r2_at + 3)]),
            (vec![(true, one), (false, 20)], true)
        );
        // Without the free list, the unmarked space stops the walk cleanly.
        let (steps, err) = walk_all(&file, FileOffset::new(100), end, &[]);
        assert_eq!(steps.len(), 2);
        assert_eq!(err.expect("stops").offset(), Some(free_first));
    }

    /// A file of gap markers is a few steps, not one for each byte: markers
    /// shorter than themselves stop the walk, and gaps that touch are one.
    #[test]
    fn a_file_of_markers_walks_in_a_few_steps() {
        let mut file = vec![0u8; 100];
        file.extend(std::iter::repeat_n(0xFF_u8, 4096));
        let end = FileOffset::new(u64::try_from(file.len()).expect("small"));
        let (steps, err) = walk_all(&file, FileOffset::new(100), end, &[]);
        assert!(steps.is_empty());
        assert_eq!(err.expect("stops").offset(), Some(FileOffset::new(100)));

        let mut file = vec![0u8; 100];
        for _ in 0..1024 {
            file.extend_from_slice(&(-4i32).to_be_bytes());
        }
        let r_at = u64::try_from(file.len()).expect("small");
        file.extend_from_slice(&record(r_at, 3));
        let end = FileOffset::new(u64::try_from(file.len()).expect("small"));
        let (steps, err) = walk_all(&file, FileOffset::new(100), end, &[]);
        assert!(err.is_none(), "{err:?}");
        assert!(matches!(
            steps[..],
            [Step::Gap { len: 4096 }, Step::Record(_)]
        ));
    }

    /// A record cut short by the end of the walk is still a step: its key
    /// is read from the bytes there are.
    #[test]
    fn a_record_past_the_end_is_read_as_far_as_it_goes() {
        let mut file = vec![0u8; 100];
        file.extend_from_slice(&record(100, 40));
        let cut = FileOffset::new(u64::try_from(file.len()).expect("small") - 5);
        let (steps, err) = walk_all(&file, FileOffset::new(100), cut, &[]);
        assert!(err.is_none(), "{err:?}");
        assert!(matches!(steps[..], [Step::Record(_)]));
    }

    /// Free segments in any order, overlapping or not, are skipped.
    #[test]
    fn free_segments_need_no_order() {
        let seg = |a: u64, b: u64| FreeSegment {
            first: FileOffset::new(a),
            last: FileOffset::new(b),
        };
        assert_eq!(
            normalized(&[
                seg(50, 60),
                seg(10, 20),
                seg(15, 30),
                seg(31, 40),
                seg(9, 3)
            ]),
            [seg(10, 40), seg(50, 60)]
        );
    }

    /// Four zero bytes where a record should start are no record and no gap:
    /// the walk stops there and says which.
    #[test]
    fn zero_nbytes_is_not_a_gap() {
        let file = vec![0u8; 200];
        let end = FileOffset::new(200);
        let (steps, err) = walk_all(&file, FileOffset::new(100), end, &[]);
        assert!(steps.is_empty());
        let e = err.expect("stops");
        assert_eq!(e.offset(), Some(FileOffset::new(100)));
        assert!(
            e.to_string()
                .contains("zero Nbytes where a record was expected"),
            "{e}"
        );
    }
}
