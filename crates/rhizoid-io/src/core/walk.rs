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
pub(crate) fn normalized(free: &[FreeSegment]) -> Vec<FreeSegment> {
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

/// [`walk`], for who will write into the free space. `free`, which a damaged
/// file may say of records in use, is believed only where there is neither a
/// record nor a marker, and only up to the first record in it: each says
/// where it is, so none is passed over. That reads the space.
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
    // Whether listed space was passed since the last record: what looks like
    // a marker may then be the inside of a record.
    let mut unsure = false;
    // Where such space was cut short, for what says it is a record.
    let mut cut = None;
    let mut at = begin;
    let mut stopped = None;
    while at < end {
        // Free space listed in the free list may carry no marker at all.
        let i = free.partition_point(|s| s.first <= at);
        let listed = i.checked_sub(1).and_then(|i| free.get(i));
        let listed = listed.filter(|seg| at <= seg.last && cut != Some(at));
        let past = |seg: &FreeSegment| seg.last.get().saturating_add(1).min(end.get());
        if trusted && let Some(seg) = listed {
            let stop = past(seg);
            gap = gap.saturating_add(stop - at.get());
            at = FileOffset::new(stop);
            continue;
        }
        // A marker is written over the start of what was a record, whose
        // key may still say where it is.
        let mut from = at.get().saturating_add(MIN_GAP);
        let found = match (step(source, &mut window, at, end), listed) {
            (Err(e), Some(seg)) if !e.source_failed() => {
                unsure = true;
                from = at.get();
                Ok((Step::Gap { len: 0 }, past(seg) - at.get()))
            }
            (Ok((Step::Gap { len }, _)), _) if unsure && len > end.get() - at.get() => {
                Err(Error::malformed("a free gap past the end of the file")
                    .with_context(Context::Offset(at)))
            }
            (found, _) => found,
        };
        let found = found.and_then(|(step, len)| match step {
            Step::Gap { .. } if unsure => {
                let stop = FileOffset::new(at.get().saturating_add(len));
                let next = record_in(source, &mut window, from, stop, end)?;
                cut = (next < stop).then_some(next);
                let len = next.get() - at.get();
                Ok((Step::Gap { len }, len))
            }
            step => Ok((step, len)),
        });
        match found {
            Ok((Step::Gap { len }, _)) => {
                gap = gap.saturating_add(len);
                match at.checked_add(len) {
                    Some(next) => at = next,
                    None => break,
                }
            }
            Ok((record, len)) => {
                unsure = false;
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

/// Where the first key that says it is where it is starts in `from..stop`, or
/// `stop`. Its bytes may go on to `end`.
///
/// # Errors
///
/// Those of the source.
fn record_in(
    source: &dyn ReadAt,
    window: &mut Window,
    mut from: u64,
    stop: FileOffset,
    end: FileOffset,
) -> Result<FileOffset> {
    while from < stop.get() {
        let n = MAX_KEY_PROBE.min(end.get().saturating_sub(from));
        let bytes = window.get(source, from, n, end.get())?;
        let mut looked = 0;
        for (here, head) in (from..stop.get()).zip(bytes.windows(KEY_START)) {
            if says_it_is_at(head, here) {
                return Ok(FileOffset::new(here));
            }
            looked += 1;
        }
        // Too few bytes are left for a key.
        if looked == 0 {
            break;
        }
        from = from.saturating_add(looked);
    }
    Ok(stop)
}

/// The bytes of a key up to its own offset, of 64 bits.
const KEY_START: usize = 26;

/// Whether `head` starts a record that says it is at `here`: not what is left
/// of one that was freed, whose length is a marker, or nothing.
fn says_it_is_at(head: &[u8], here: u64) -> bool {
    // `Nbytes`, the version, `ObjLen`, the date, `KeyLen`, the cycle, then
    // the offset, of 64 bits in versions above 1000.
    let field = |from: usize, len: usize| {
        let bytes = head.get(from..from.saturating_add(len))?;
        Some(bytes.iter().fold(0u64, |n, &b| (n << 8) | u64::from(b)))
    };
    let has_length = field(0, 4).is_some_and(|n| n > 0 && n <= u64::from(i32::MAX.unsigned_abs()));
    let large = field(4, 2).is_some_and(|version| version > 1000);
    has_length && field(18, if large { 8 } else { 4 }) == Some(here)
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

    /// The records and gaps a doubting walk finds, and whether it stopped.
    fn doubting(
        file: &dyn ReadAt,
        end: u64,
        free: &[(u64, u64)],
    ) -> Result<(Vec<(char, u64)>, bool)> {
        let free: Vec<_> = (free.iter())
            .map(|&(first, last)| FreeSegment {
                first: FileOffset::new(first),
                last: FileOffset::new(last),
            })
            .collect();
        let mut steps = Vec::new();
        let (begin, end) = (FileOffset::new(100), FileOffset::new(end));
        let stopped = walk_doubting(file, begin, end, &free, &mut |s| {
            steps.push(match s {
                Step::Record(k) => ('R', u64::from(k.nbytes)),
                Step::Gap { len } => ('G', len),
            });
            Ok(())
        })?;
        Ok((steps, stopped.is_some()))
    }

    /// A file whose list of free space may lie: a record, 50 bytes of
    /// neither, a record whose data reads as markers, and another.
    #[test]
    fn a_doubted_list_is_never_believed_of_a_record() {
        let len = |b: &[u8]| u64::try_from(b.len()).expect("small");
        let mut file = vec![0u8; 100];
        file.extend(record(100, 10));
        let hole = len(&file);
        file.resize(file.len() + 50, 0);
        let second = len(&file);
        let mut b = record(second, 300);
        let b_len = len(&b);
        // -20, again and again: as good a marker as any.
        for word in b[100..].chunks_exact_mut(4) {
            word.copy_from_slice(&(-20i32).to_be_bytes());
        }
        file.extend(b);
        let third = len(&file);
        file.extend(record(third, 5));
        let end = len(&file);
        let (a_len, c_len) = (hole - 100, end - third);
        let whole = vec![('R', a_len), ('G', 50), ('R', b_len), ('R', c_len)];

        let walk = |free: &[(u64, u64)]| doubting(&file, end, free).expect("a source that reads");
        assert_eq!(walk(&[(hole, second - 1)]), (whole.clone(), false));
        // The list says that records are free: from the hole to the start,
        // the inside, each marker and the end of the next, over both, and to
        // the end of the file and past it; and of the first record.
        for last in (second..third + 40).chain([end - 1, end, u64::MAX]) {
            assert_eq!(walk(&[(hole, last)]), (whole.clone(), false), "{last}");
        }
        assert_eq!(walk(&[(100, end)]), (whole.clone(), false));
        // Short of the next record, only what it says is free is, and the
        // walk stops.
        let short = (vec![('R', a_len), ('G', 20)], true);
        assert_eq!(walk(&[(hole, hole + 19)]), short);
        assert_eq!(walk(&[]), (vec![('R', a_len)], true));

        // A record that says where it is and is damaged stops the walk too.
        let mut damaged = file.clone();
        let key_len = usize::try_from(second).expect("small") + 14;
        damaged[key_len..key_len + 2].fill(0);
        let found = doubting(&damaged, end, &[(hole, end)]).expect("a source that reads");
        assert_eq!(found, (vec![('R', a_len), ('G', 50)], true));
    }

    /// Markers after listed space are looked into, and do not leave the file.
    #[test]
    fn markers_after_doubted_space_hide_no_record() {
        let mut file = vec![0u8; 150];
        let second = 200;
        // A marker that says it goes on over the record after it.
        for (jump, stops) in [(-60i32, false), (-50, false), (i32::MIN + 1, true)] {
            file.truncate(150);
            file.extend(jump.to_be_bytes());
            // What was a record there, but for the marker over its start.
            file.extend(&record(150, 30)[4..50]);
            assert_eq!(file.len(), 200);
            file.extend(record(second, 30));
            let end = u64::try_from(file.len()).expect("small");
            let found = doubting(&file, end, &[(100, 149)]).expect("a source that reads");
            let record = (100, end - second);
            let expected = if stops {
                (vec![('G', 50)], true)
            } else {
                (vec![('G', record.0), ('R', record.1)], false)
            };
            assert_eq!(found, expected, "{jump}");
        }
    }

    /// Records past 2 GiB have offsets of 64 bits; space longer than what is
    /// read at once is looked at whole, and where two reads meet.
    #[test]
    fn records_are_found_wherever_they_are() {
        let probe = usize::try_from(MAX_KEY_PROBE).expect("small");
        for pad in (probe - 30..probe + 5).chain([3 * probe]) {
            let at = u64::try_from(100 + pad).expect("small");
            let mut file = vec![0u8; 100 + pad];
            file.extend(record(at, 7));
            let end = u64::try_from(file.len()).expect("small");
            let found = doubting(&file, end, &[(100, end)]).expect("a source that reads");
            let gap = u64::try_from(pad).expect("small");
            assert_eq!(found, (vec![('G', gap), ('R', end - at)], false), "{pad}");
        }
        let here = 5_000_000_000u64;
        let mut head = [0u8; KEY_START];
        head[..4].copy_from_slice(&1i32.to_be_bytes());
        head[4..6].copy_from_slice(&1004u16.to_be_bytes());
        head[18..].copy_from_slice(&here.to_be_bytes());
        assert!(says_it_is_at(&head, here) && !says_it_is_at(&head, here + 1));
        head[4..6].copy_from_slice(&4u16.to_be_bytes());
        assert!(says_it_is_at(&head, 1) && !says_it_is_at(&head, here));
        // Freed: a marker over its length, or nothing.
        for freed in [0, -1, -50, i32::MIN] {
            head[..4].copy_from_slice(&freed.to_be_bytes());
            assert!(!says_it_is_at(&head, 1), "{freed}");
        }
        head[..4].copy_from_slice(&i32::MAX.to_be_bytes());
        assert!(says_it_is_at(&head, 1));
    }

    /// A source that fails says nothing of what is there.
    #[test]
    fn a_source_that_fails_makes_no_free_space() {
        #[derive(Debug)]
        struct Fails;
        impl ReadAt for Fails {
            fn len(&self) -> std::io::Result<u64> {
                Ok(1000)
            }
            fn read_at(&self, _: std::ops::Range<FileOffset>) -> std::io::Result<Bytes> {
                Err(std::io::Error::other("the network is down"))
            }
        }
        let e = doubting(&Fails, 1000, &[(100, 999)]).expect_err("the source fails");
        assert!(e.source_failed(), "{e}");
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
