//! The match finder behind Zstandard's levels.
//!
//! ruzstd's encoder has one speed, and its match finder keeps one candidate
//! per hash: on a tree's baskets that leaves a third of what zstd's first
//! level saves. This one is a classic hash chain: every position is linked
//! to the one before it with the same four bytes, and a search follows the
//! links as deep as the level allows, optionally trying the next byte for a
//! longer match first. ruzstd still writes the frame, so the output is an
//! ordinary Zstandard frame that any decoder reads.

use ruzstd::encoding::{CompressionLevel, FrameCompressor, Matcher, Sequence};

/// The shortest match worth a sequence.
const MIN_MATCH: usize = 4;
/// What one call to the matcher compresses: Zstandard's largest block.
const BLOCK: usize = 128 * 1024;
/// The smallest and largest hash tables, as powers of two. A basket of a few
/// kilobytes must not pay for clearing a table sized for megabytes.
const HASH_BITS: std::ops::RangeInclusive<u32> = 10..=17;
/// The smallest window a frame may declare.
const MIN_WINDOW: usize = 1024;

/// How hard matches are looked for.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
struct Effort {
    /// How far back a match may be: the frame's window.
    window: usize,
    /// How many earlier positions with the same hash are tried.
    depth: usize,
    /// A match this long ends the search.
    nice: usize,
    /// Whether the next position is tried for a longer match first.
    lazy: bool,
}

impl Effort {
    /// What ROOT's level `level` (1 to 9) asks for. ROOT asks the C library
    /// for twice the level; these settings follow the same curve as far as
    /// a hash chain goes, which is about that library's level 5.
    const fn of(level: u8) -> Self {
        let (window_bits, depth, nice, lazy) = match level {
            0 | 1 => (20, 1, 32, false),
            2 => (20, 2, 32, false),
            3 => (20, 4, 48, false),
            4 => (21, 4, 48, true),
            5 => (21, 8, 64, true),
            6 => (21, 16, 96, true),
            7 => (22, 32, 128, true),
            8 => (22, 64, 192, true),
            _ => (23, 256, 258, true),
        };
        Self {
            window: 1 << window_bits,
            depth,
            nice,
            lazy,
        }
    }
}

/// Compresses `block` into one Zstandard frame at ROOT's level `level`.
pub(super) fn compress(block: &[u8], level: u8) -> Vec<u8> {
    let mut out = Vec::with_capacity(block.len() / 2);
    let matcher = ChainMatcher::new(Effort::of(level), block.len());
    // The level given here only picks ruzstd's block writer, of which there
    // is one; the matcher is what the level changes.
    let mut frame = FrameCompressor::new_with_matcher(matcher, CompressionLevel::Fastest);
    frame.set_source(block);
    frame.set_drain(&mut out);
    frame.compress();
    out
}

struct ChainMatcher {
    effort: Effort,
    /// The window, and the block being compressed at its end.
    data: Vec<u8>,
    /// Where the last block committed starts in `data`.
    block: usize,
    /// The last position with each hash, plus one (0: none).
    head: Vec<u32>,
    /// For each position of `data`, the one before it with its hash, plus
    /// one (0: none).
    prev: Vec<u32>,
    /// How many bits of a hash index `head`.
    bits: u32,
    /// A block handed out and given back, for reuse.
    spare: Option<Vec<u8>>,
}

/// A stored position as an index. Positions fit: a compressed block of a
/// ROOT record is under 16 MiB, and the window is at most 8 MiB.
fn index(stored: u32) -> usize {
    usize::try_from(stored).unwrap_or(usize::MAX)
}

/// How many bytes `left` and `right` share at their start.
fn common(left: &[u8], right: &[u8]) -> usize {
    // Eight bytes at a time: the first that differ are found in their XOR.
    let mut shared = 0;
    for (ours, theirs) in left.as_chunks::<8>().0.iter().zip(right.as_chunks::<8>().0) {
        let differing = u64::from_le_bytes(*ours) ^ u64::from_le_bytes(*theirs);
        if differing != 0 {
            return shared + index(differing.trailing_zeros() / 8);
        }
        shared += 8;
    }
    let (left, right) = (
        left.get(shared..).unwrap_or_default(),
        right.get(shared..).unwrap_or_default(),
    );
    shared
        + left
            .iter()
            .zip(right)
            .take_while(|(ours, theirs)| ours == theirs)
            .count()
}

impl ChainMatcher {
    /// A matcher for `len` bytes of input.
    fn new(effort: Effort, len: usize) -> Self {
        let bits = (usize::BITS - len.leading_zeros()).clamp(*HASH_BITS.start(), *HASH_BITS.end());
        // A frame declares its window, and a decoder may allocate it: one
        // larger than the data would cost every reader for nothing.
        let window = effort.window.min(len.max(MIN_WINDOW).next_power_of_two());
        Self {
            effort: Effort { window, ..effort },
            data: Vec::new(),
            block: 0,
            head: vec![0; 1 << bits],
            prev: Vec::new(),
            bits,
            spare: None,
        }
    }

    /// The hash of the four bytes at the start of `bytes`.
    fn hash(&self, bytes: &[u8]) -> Option<usize> {
        let four: [u8; 4] = bytes.get(..4)?.try_into().ok()?;
        let mixed = u32::from_le_bytes(four).wrapping_mul(2_654_435_761);
        Some(index(mixed >> (32 - self.bits)))
    }

    /// Records position `at` under its hash.
    fn insert(&mut self, at: usize) {
        let Some(hash) = self.data.get(at..).and_then(|rest| self.hash(rest)) else {
            return;
        };
        if let (Some(head), Some(prev)) = (self.head.get_mut(hash), self.prev.get_mut(at)) {
            *prev = *head;
            *head = u32::try_from(at + 1).unwrap_or(0);
        }
    }

    /// The longest match for position `at` among earlier positions inside
    /// the window: where it starts and how long it is.
    fn longest(&self, at: usize, end: usize) -> Option<(usize, usize)> {
        let here = self.data.get(at..end)?;
        let mut candidate = index(*self.head.get(self.hash(here)?)?);
        let lowest = at.saturating_sub(self.effort.window);
        let mut best: Option<(usize, usize)> = None;
        for _ in 0..self.effort.depth {
            // Positions are stored plus one, and a chain only goes back.
            let Some(from) = candidate.checked_sub(1) else {
                break;
            };
            if from < lowest || from >= at {
                break;
            }
            let len = common(self.data.get(from..end)?, here);
            if len >= MIN_MATCH && best.is_none_or(|(_, longest)| len > longest) {
                best = Some((from, len));
                if len >= self.effort.nice {
                    break;
                }
            }
            candidate = index(*self.prev.get(from)?);
        }
        best
    }

    /// Drops what is before the window, once that is worth a copy.
    fn slide(&mut self) {
        let keep = self.effort.window;
        if self.data.len() < 2 * keep + BLOCK {
            return;
        }
        let cut = self.data.len() - keep;
        self.data.drain(..cut);
        self.prev.drain(..cut);
        // A position that falls off the front becomes "none".
        let moved = u32::try_from(cut).unwrap_or(u32::MAX);
        for slot in self.head.iter_mut().chain(self.prev.iter_mut()) {
            *slot = slot.saturating_sub(moved);
        }
    }
}

impl Matcher for ChainMatcher {
    fn get_next_space(&mut self) -> Vec<u8> {
        let mut space = self.spare.take().unwrap_or_default();
        space.clear();
        space.resize(BLOCK, 0);
        space
    }

    fn get_last_space(&mut self) -> &[u8] {
        self.data.get(self.block..).unwrap_or_default()
    }

    fn commit_space(&mut self, space: Vec<u8>) {
        self.slide();
        self.block = self.data.len();
        self.data.extend_from_slice(&space);
        self.prev.resize(self.data.len(), 0);
        self.spare = Some(space);
    }

    fn skip_matching(&mut self) {
        for at in self.block..self.data.len() {
            self.insert(at);
        }
    }

    fn start_matching(&mut self, mut handle_sequence: impl for<'a> FnMut(Sequence<'a>)) {
        let end = self.data.len();
        let (mut at, mut literals) = (self.block, self.block);
        while at < end {
            // A block's first sequence carries a literal. ruzstd cannot
            // write the table of literal lengths of a block where every one
            // is zero, which is what a block made of matches end to end
            // would give it.
            let found = if at == self.block {
                None
            } else {
                self.longest(at, end)
            };
            let Some((mut from, mut len)) = found else {
                self.insert(at);
                at += 1;
                continue;
            };
            // A match longer by two bytes, one byte on, is worth leaving
            // this byte as a literal.
            let mut inserted = false;
            while self.effort.lazy && at + 1 < end {
                self.insert(at);
                inserted = true;
                match self.longest(at + 1, end) {
                    Some((next, longer)) if longer > len + 1 => {
                        at += 1;
                        (from, len) = (next, longer);
                        inserted = false;
                    }
                    _ => break,
                }
            }
            handle_sequence(Sequence::Triple {
                literals: self.data.get(literals..at).unwrap_or_default(),
                offset: at - from,
                match_len: len,
            });
            // A position goes into its chain once: twice would link it to
            // itself and cut the chain behind it.
            for covered in at + usize::from(inserted)..at + len {
                self.insert(covered);
            }
            at += len;
            literals = at;
        }
        if literals < end {
            handle_sequence(Sequence::Literals {
                literals: self.data.get(literals..end).unwrap_or_default(),
            });
        }
    }

    fn reset(&mut self, _: CompressionLevel) {
        self.data.clear();
        self.prev.clear();
        self.head.fill(0);
        self.block = 0;
    }

    fn window_size(&self) -> u64 {
        u64::try_from(self.effort.window).unwrap_or(u64::MAX)
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use super::*;

    /// Bytes that look like a tree's: counters and slowly changing values,
    /// with no two stretches quite alike.
    fn sample(len: usize) -> Vec<u8> {
        let mut state = 0x9E37_79B9_u32;
        (0..len / 8)
            .flat_map(|i| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let count = u32::try_from(i / 3).expect("small");
                let noise = (state >> 20) & 0xFF;
                [count.to_be_bytes(), (1000 + noise).to_be_bytes()].concat()
            })
            .collect()
    }

    fn decode(frame: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        ruzstd::decoding::StreamingDecoder::new(frame)
            .expect("a frame")
            .read_to_end(&mut out)
            .expect("decodes");
        out
    }

    #[test]
    fn every_level_round_trips() {
        let inputs = [
            Vec::new(),
            vec![7],
            b"abc".to_vec(),
            vec![0; 300_000],
            sample(200_000),
            (0..=255).cycle().take(70_000).collect(),
        ];
        for level in 1..=9 {
            for input in &inputs {
                assert_eq!(&decode(&compress(input, level)), input, "level {level}");
            }
        }
    }

    #[test]
    fn deeper_searches_compress_more() {
        let input = sample(400_000);
        let built_in = ruzstd::encoding::compress_to_vec(&input[..], CompressionLevel::Fastest);
        let (one, five, nine) = (
            compress(&input, 1).len(),
            compress(&input, 5).len(),
            compress(&input, 9).len(),
        );
        assert!(one < built_in.len(), "{one} vs {}", built_in.len());
        // The longest match is not always the cheapest to write, so the
        // deepest search is only held to beating the shallowest.
        assert!(five < one, "{five} vs {one}");
        assert!(nine < one, "{nine} vs {one}");
    }

    #[test]
    fn matches_are_found_across_the_sliding_window() {
        // Three times the window and a block: the buffer slides, and the
        // positions kept must still point at the right bytes.
        let effort = Effort {
            window: BLOCK,
            ..Effort::of(5)
        };
        let input = sample(3 * (2 * effort.window + BLOCK));
        let mut out = Vec::new();
        let matcher = ChainMatcher::new(effort, input.len());
        assert_eq!(matcher.effort.window, effort.window);
        let mut frame = FrameCompressor::new_with_matcher(matcher, CompressionLevel::Fastest);
        frame.set_source(&input[..]);
        frame.set_drain(&mut out);
        frame.compress();
        assert!(out.len() < input.len() / 2, "{}", out.len());
        assert_eq!(decode(&out), input);
    }

    #[test]
    fn a_small_block_declares_a_small_window() {
        let matcher = ChainMatcher::new(Effort::of(9), 5000);
        assert_eq!(matcher.window_size(), 8192);
        assert_eq!(matcher.head.len(), 1 << 13);
        let matcher = ChainMatcher::new(Effort::of(9), 0);
        assert_eq!(matcher.window_size(), 1024);
        assert_eq!(matcher.head.len(), 1 << 10);
        let matcher = ChainMatcher::new(Effort::of(1), 1 << 24);
        assert_eq!(matcher.window_size(), 1 << 20);
        assert_eq!(matcher.head.len(), 1 << 17);
    }

    #[test]
    fn common_prefixes_are_counted() {
        assert_eq!(common(b"", b"abc"), 0);
        assert_eq!(common(b"abcdefghij", b"abcdefghij"), 10);
        assert_eq!(common(b"abcdefghij", b"abcdefghiX"), 9);
        assert_eq!(common(b"abcdefghij", b"abcXefghij"), 3);
        assert_eq!(common(b"abcdefghijklmnopqrs", b"abcdefghijklmnopqXs"), 17);
    }
}
