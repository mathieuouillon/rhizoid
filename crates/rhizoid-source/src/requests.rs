//! How the sources that make a request for each read bound its size: for
//! rhizoid's own crates, and no part of the API.

use std::io;
use std::ops::Range;

use bytes::Bytes;

/// The most bytes one request asks for, and that a source over HTTP asks for
/// at a time: a request has a timeout, its answer included, and requests made
/// together share the link.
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

#[cfg(test)]
mod tests {
    use super::*;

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
