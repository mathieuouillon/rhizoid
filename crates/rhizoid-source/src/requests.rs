//! How the sources that make a request for each read bound its size, and
//! tell whether its answer is of the version of the file they opened: for
//! rhizoid's own crates, and no part of the API.

use std::io;
use std::ops::Range;
use std::time::Duration;

use bytes::Bytes;

/// The most bytes one request asks for, and that a source over HTTP asks for
/// at a time: what is retried when one fails, and what an object store's
/// timeout, which is for a whole answer, must be enough for.
pub const MAX_REQUEST: u64 = 8 << 20;

/// Ranges of a file, cut in pieces of at most [`MAX_REQUEST`] bytes.
#[derive(Debug)]
pub struct Pieces {
    pieces: Vec<Range<u64>>,
    /// How many pieces each range is cut in.
    counts: Vec<usize>,
}

impl Pieces {
    /// Cuts `ranges`, which are in the file; an empty one has no piece.
    #[must_use]
    pub fn new(ranges: &[Range<u64>]) -> Self {
        let mut pieces = Vec::with_capacity(ranges.len());
        let mut counts = Vec::with_capacity(ranges.len());
        for r in ranges {
            let before = pieces.len();
            let mut at = r.start;
            while at < r.end {
                let end = r.end.min(at.saturating_add(MAX_REQUEST));
                pieces.push(at..end);
                at = end;
            }
            counts.push(pieces.len() - before);
        }
        Self { pieces, counts }
    }

    /// The pieces, in the order of the ranges.
    #[must_use]
    pub fn as_slice(&self) -> &[Range<u64>] {
        &self.pieces
    }

    /// The bytes of each range, from those of the pieces, in order. Only a
    /// range cut in several is copied.
    ///
    /// # Errors
    ///
    /// If there are fewer than there are pieces.
    pub fn join(self, got: Vec<Bytes>) -> io::Result<Vec<Bytes>> {
        let mut got = got.into_iter();
        let mut next = || {
            got.next()
                .ok_or_else(|| io::Error::other("a range was not read"))
        };
        let mut lens = self.pieces.iter().map(|p| p.end - p.start);
        let mut out = Vec::with_capacity(self.counts.len());
        for n in self.counts {
            let len: u64 = lens.by_ref().take(n).sum();
            out.push(match n {
                0 => Bytes::new(),
                1 => next()?,
                _ => {
                    let len = usize::try_from(len).map_err(io::Error::other)?;
                    let mut whole = Vec::with_capacity(len);
                    for _ in 0..n {
                        whole.extend_from_slice(&next()?);
                    }
                    whole.into()
                }
            });
        }
        Ok(out)
    }
}

/// The first of `pieces` to ask for together, and the others: at most `most`
/// of them and [`MAX_REQUEST`] bytes, and at least one.
#[must_use]
pub fn together(pieces: &[Range<u64>], most: usize) -> (&[Range<u64>], &[Range<u64>]) {
    let mut bytes = 0_u64;
    let fit = pieces.iter().take(most).take_while(|p| {
        bytes = bytes.saturating_add(p.end.saturating_sub(p.start));
        bytes <= MAX_REQUEST
    });
    let n = fit.count().max(1).min(pieces.len());
    pieces.split_at(n)
}

/// What a server says of the version of a file: its `ETag` and its date, as
/// text, either of which may be missing.
#[derive(Clone, Debug, Default)]
pub struct Version {
    /// The `ETag`, as given.
    pub e_tag: Option<String>,
    /// The date of the last change.
    pub date: Option<String>,
}

/// How old the date of a file must be to tell a version by (RFC 7232, 2.2.2,
/// had the same minute).
const SETTLED: Duration = Duration::from_secs(60);

impl Version {
    /// This version, as seen at open in an answer made `age` after its date,
    /// if that is known. A date of less than a minute is left out, as is one
    /// of unknown age: the server may give the present one in every answer,
    /// and another would then not say that the file changed.
    #[must_use]
    pub fn at_open(mut self, age: Option<Duration>) -> Self {
        if age.is_none_or(|age| age < SETTLED) {
            self.date = None;
        }
        self
    }

    /// Why an answer that says `now` is of another version than this one, or
    /// `None` if it may be of the same.
    ///
    /// Two `ETag`s are compared as weak ones (RFC 9110, 8.8.3.2): the bytes
    /// may be those seen at open although a proxy made the `ETag` weak. When
    /// they differ, the same date says that the file is the same, served by
    /// mirrors that make an `ETag` each. Without two `ETag`s, the dates are
    /// compared; without two dates, there is nothing to tell by.
    #[must_use]
    pub fn differs(&self, now: &Self) -> Option<String> {
        let opaque = |tag: &str| tag.strip_prefix("W/").unwrap_or(tag).to_owned();
        let dates = self.date.as_ref().zip(now.date.as_ref());
        match (self.e_tag.as_ref().zip(now.e_tag.as_ref()), dates) {
            (Some((was, is)), _) if opaque(was) == opaque(is) => None,
            (_, Some((was, is))) if was == is => None,
            (Some((was, is)), _) => Some(format!("its ETag is {is}, it was {was}")),
            (None, Some((was, is))) => Some(format!("its date is {is}, it was {was}")),
            (None, None) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The reason names what differs, as the server gave it.
    #[test]
    fn a_version_that_differs_says_how() {
        let version = |e_tag: &str, date: &str| {
            let given = |s: &str| (!s.is_empty()).then(|| s.to_owned());
            Version {
                e_tag: given(e_tag),
                date: given(date),
            }
        };
        let differs = |was: Version, is: Version| was.differs(&is);
        assert_eq!(
            differs(version("\"a\"", "1"), version("W/\"b\"", "2")).as_deref(),
            Some("its ETag is W/\"b\", it was \"a\"")
        );
        assert_eq!(
            differs(version("\"a\"", "1"), version("", "2")).as_deref(),
            Some("its date is 2, it was 1")
        );
        assert_eq!(differs(version("\"a\"", "1"), version("\"b\"", "1")), None);
        assert_eq!(
            differs(version("W/\"a\"", "1"), version("\"a\"", "2")),
            None
        );
        assert_eq!(differs(version("\"a\"", ""), version("", "2")), None);
    }

    /// Only a date a minute old is one to compare with; the `ETag` is kept.
    #[test]
    fn a_recent_date_is_left_out() {
        let kept = |age| {
            let version = Version {
                e_tag: Some("\"a\"".to_owned()),
                date: Some("1".to_owned()),
            }
            .at_open(age);
            assert_eq!(version.e_tag.as_deref(), Some("\"a\""));
            version.date.is_some()
        };
        assert!(!kept(None));
        assert!(!kept(Some(Duration::from_millis(59_999))));
        assert!(kept(Some(Duration::from_secs(60))));
    }

    /// A range of the largest size is one piece, not copied; one byte more is
    /// two, joined; an empty range is none.
    #[test]
    fn ranges_are_cut_and_joined() {
        let ranges = [3..3, 10..10 + MAX_REQUEST, 0..MAX_REQUEST + 1, 7..9];
        let pieces = Pieces::new(&ranges);
        let cut = [
            10..10 + MAX_REQUEST,
            0..MAX_REQUEST,
            MAX_REQUEST..MAX_REQUEST + 1,
            7..9,
        ];
        assert_eq!(pieces.as_slice(), cut);
        let full = Bytes::from(vec![1; 8 << 20]);
        let got = vec![
            full.clone(),
            full.clone(),
            Bytes::from_static(&[2]),
            Bytes::from_static(&[3, 4]),
        ];
        let out = pieces.join(got).expect("all there");
        assert_eq!(out[0], &[][..]);
        assert_eq!(out[1].as_ptr(), full.as_ptr());
        assert_eq!((out[2].len(), out[2][0]), ((8 << 20) + 1, 1));
        assert_eq!(out[2].last(), Some(&2));
        assert_eq!(out[3], &[3, 4][..]);
        let e = Pieces::new(&ranges).join(vec![full]).expect_err("missing");
        assert_eq!(e.to_string(), "a range was not read");
    }

    #[test]
    fn requests_are_bounded_in_bytes_and_ranges() {
        let half = MAX_REQUEST / 2;
        let pieces = [0..half, half..MAX_REQUEST, MAX_REQUEST..MAX_REQUEST + 1];
        assert_eq!(together(&pieces, 64).0.len(), 2);
        assert_eq!(together(&pieces, 64).1, &pieces[2..]);
        assert_eq!(together(&pieces, 1).0.len(), 1);
        // At least one, whatever its size.
        assert_eq!(together(&[0..MAX_REQUEST * 2, 0..1], 64).0.len(), 1);
        assert_eq!(together(&[], 64).0.len(), 0);
    }
}
