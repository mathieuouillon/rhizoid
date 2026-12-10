//! The files of a list of real files (`tools/real-files.txt`), and the
//! share of them one of the nightly's jobs reads: `examples/survey.rs`
//! (`--shard I/N`) and the comparisons with uproot (`RHIZOID_CORPUS_SHARD`)
//! take them alike.
//!
//! A line of the list is `REFUSED UNDECODED SURVEY UPROOT URL`: the most
//! branches the file may refuse and keep undecoded, the seconds the survey
//! and the comparison with uproot took it on the nightly, and its URL; `#`
//! starts a comment. The seconds balance the shares: a file that takes
//! more than a share's even part, the total over N, is read in parts, as
//! few as bring each under it; then each file or part, the longest first,
//! goes to the share that has the least so far. A branch (or field) is in
//! part `j` of `p` when the FNV-1a hash of its name, its tree's before it
//! (`TREE\tBRANCH`), is `j` modulo `p`, as `tests/cross/uproot_leaves.py`
//! and `uproot_leaves_rntuple.py` take them with `--part J/P`.
#![allow(dead_code, reason = "each user takes part of it")]

/// A file of the list.
#[derive(Clone, Debug)]
pub(crate) struct Listed {
    /// The most branches it may refuse.
    pub(crate) refused: usize,
    /// The most it may read with objects kept undecoded.
    pub(crate) undecoded: usize,
    /// The seconds the survey took it.
    pub(crate) survey: u64,
    /// The seconds the comparison with uproot took it.
    pub(crate) uproot: u64,
    pub(crate) url: String,
}

/// Part `index` (from 0) of `of` of a file's branches: all of them if
/// `of` is 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Part {
    pub(crate) index: u64,
    pub(crate) of: u64,
}

impl Part {
    pub(crate) const WHOLE: Self = Self { index: 0, of: 1 };

    /// Whether the branch `branch` of `tree` is in this part.
    pub(crate) fn holds(self, tree: &str, branch: &str) -> bool {
        self.of <= 1 || fnv1a(&[tree.as_bytes(), b"\t", branch.as_bytes()]) % self.of == self.index
    }

    /// `J/P`, from 1, as the scripts take it.
    pub(crate) fn arg(self) -> String {
        format!("{}/{}", self.index + 1, self.of)
    }
}

/// The 64-bit FNV-1a hash of `parts`, one after the other.
pub(crate) fn fnv1a(parts: &[&[u8]]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &byte in parts.iter().copied().flatten() {
        hash = (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// The files of a list's text; `path` names it in errors.
pub(crate) fn parse(path: &str, text: &str) -> Result<Vec<Listed>, String> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or_default().trim();
        if line.is_empty() {
            continue;
        }
        let words: Vec<&str> = line.split_whitespace().collect();
        let [refused, undecoded, survey, uproot, url] = words[..] else {
            return Err(format!(
                "{path}: not `REFUSED UNDECODED SURVEY UPROOT URL`: {line}"
            ));
        };
        let number = |w: &str| w.parse::<u64>().map_err(|e| format!("{path}: {w}: {e}"));
        let count = |w: &str| w.parse::<usize>().map_err(|e| format!("{path}: {w}: {e}"));
        out.push(Listed {
            refused: count(refused)?,
            undecoded: count(undecoded)?,
            survey: number(survey)?,
            uproot: number(uproot)?,
            url: url.to_owned(),
        });
    }
    Ok(out)
}

/// The share `I/N` (1 ≤ I ≤ N), as `(I, N)`.
pub(crate) fn share(text: &str) -> Result<(usize, usize), String> {
    let parsed = text
        .split_once('/')
        .and_then(|(i, n)| Some((i.parse::<usize>().ok()?, n.parse::<usize>().ok()?)));
    match parsed {
        Some((i, n)) if (1..=n).contains(&i) => Ok((i, n)),
        _ => Err(format!("share {text}: not `I/N` with 1 ≤ I ≤ N, as `1/8`")),
    }
}

/// The files and parts of files of share `i` of `n` (from 1), by the
/// seconds `weight` gives each file, in the list's order.
pub(crate) fn assign(
    files: &[Listed],
    weight: impl Fn(&Listed) -> u64,
    (i, n): (usize, usize),
) -> Vec<(Listed, Part)> {
    // At least a second each: a file never measured still counts.
    let weights: Vec<u64> = files.iter().map(|f| weight(f).max(1)).collect();
    let total: u64 = weights.iter().sum();
    let even = total.div_ceil(n as u64).max(1);
    // (weight, file, part), the longest first, then in the list's order.
    let mut items: Vec<(u64, usize, Part)> = Vec::new();
    for (k, &w) in weights.iter().enumerate() {
        let of = w.div_ceil(even).max(1);
        for index in 0..of {
            items.push((w.div_ceil(of), k, Part { index, of }));
        }
    }
    items.sort_by_key(|&(w, k, part)| (std::cmp::Reverse(w), k, part.index));
    let mut load = vec![0_u64; n];
    let mut mine = Vec::new();
    for (w, k, part) in items {
        // The least loaded, the first of them on a tie.
        let to = (0..n).min_by_key(|&s| (load[s], s)).unwrap_or(0);
        load[to] += w;
        if to + 1 == i {
            mine.push((k, part));
        }
    }
    mine.sort_by_key(|&(k, part)| (k, part.index));
    mine.into_iter()
        .map(|(k, part)| (files[k].clone(), part))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(survey: u64) -> Listed {
        Listed {
            refused: 0,
            undecoded: 0,
            survey,
            uproot: 0,
            url: format!("root://x//{survey}"),
        }
    }

    /// Every file or part in exactly one share, a long file split, and no
    /// share far past the even part.
    #[test]
    fn shares_cover_the_list_once_and_evenly() {
        let files: Vec<Listed> = [1800, 300, 250, 200, 60, 40, 10, 5, 4, 1]
            .into_iter()
            .map(file)
            .collect();
        let n = 4;
        let shares: Vec<_> = (1..=n)
            .map(|i| assign(&files, |f| f.survey, (i, n)))
            .collect();
        let mut seen: Vec<(String, Part)> = shares
            .iter()
            .flatten()
            .map(|(f, p)| (f.url.clone(), *p))
            .collect();
        seen.sort_by(|a, b| (&a.0, a.1.index).cmp(&(&b.0, b.1.index)));
        let parts = seen.iter().filter(|(u, _)| u.ends_with("/1800")).count();
        assert_eq!(parts, 3);
        assert_eq!(seen.len(), files.len() - 1 + parts);
        seen.dedup();
        assert_eq!(seen.len(), files.len() - 1 + parts);
        let even = files
            .iter()
            .map(|f| f.survey)
            .sum::<u64>()
            .div_ceil(n as u64);
        for share in &shares {
            let load: u64 = share.iter().map(|(f, p)| f.survey.div_ceil(p.of)).sum();
            assert!(load <= even + 200, "{load} vs {even}");
        }
    }

    #[test]
    fn a_branch_is_in_one_part() {
        let of = 5;
        for name in ["a", "Events.obj", "x/y/z"] {
            let holders = (0..of)
                .filter(|&index| Part { index, of }.holds("t", name))
                .count();
            assert_eq!(holders, 1);
        }
        assert!(Part::WHOLE.holds("t", "a"));
        // What tests/cross/uproot_leaves.py's `in_part` computes.
        assert_eq!(fnv1a(&[b"t\tEvents.obj"]), 0x225f_cd87_132d_f444);
        assert!(Part { index: 3, of: 7 }.holds("t", "Events.obj"));
    }

    #[test]
    fn shares_are_named_from_one() {
        assert_eq!(share("1/8"), Ok((1, 8)));
        assert!(share("0/8").is_err());
        assert!(share("9/8").is_err());
        assert!(share("8").is_err());
    }
}
