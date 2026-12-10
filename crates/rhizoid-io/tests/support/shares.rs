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
//! goes to the share that has the least so far, and holds no other part
//! of its file. A branch (or field) is in
//! part `j` of `p` when the FNV-1a hash of its name, its tree's before it
//! (`TREE\tBRANCH`), is `j` modulo `p`, as `tests/cross/uproot_leaves_parts.py`
//! takes them for the uproot scripts' `--part J/P`.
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

/// What the survey's arguments (`examples/survey.rs`) ask to read.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Wanted {
    /// These URLs, whole, with no limits.
    Urls(Vec<String>),
    /// Share `I/N` of the list at `path` (`1/1`: all of it).
    List { path: String, share: (usize, usize) },
}

/// The survey's arguments: `URL…`, or `--list FILE [--shard I/N]`.
pub(crate) fn survey_args(args: &[String]) -> Result<Wanted, String> {
    const USAGE: &str = "usage: survey URL… | survey --list FILE [--shard I/N]";
    match args {
        [] => Err(USAGE.to_owned()),
        [flag, path] if flag == "--list" => Ok(Wanted::List {
            path: path.clone(),
            share: (1, 1),
        }),
        [flag, path, s, share] if flag == "--list" && s == "--shard" => Ok(Wanted::List {
            path: path.clone(),
            share: self::share(share)?,
        }),
        [flag, ..] if flag.starts_with("--") => Err(format!("{flag}: not understood; {USAGE}")),
        urls => match urls.iter().find(|u| u.starts_with("--")) {
            Some(flag) => Err(format!("{flag}: not understood after a URL; {USAGE}")),
            None => Ok(Wanted::Urls(urls.to_vec())),
        },
    }
}

/// How many parts each of `files` is read in, by the seconds `weight`
/// gives each, for `n` shares: as few as bring each part under a share's
/// even part, the total over `n`.
pub(crate) fn parts(files: &[Listed], weight: impl Fn(&Listed) -> u64, n: usize) -> Vec<u64> {
    let weights: Vec<u64> = files.iter().map(|f| weight(f).max(1)).collect();
    let total = weights.iter().fold(0_u64, |a, &w| a.saturating_add(w));
    let even = total.div_ceil(n.max(1) as u64).max(1);
    weights.iter().map(|w| w.div_ceil(even).max(1)).collect()
}

/// The files and parts of files of share `i` of `n` (from 1), by the
/// seconds `weight` gives each file, in the list's order. Two parts of a
/// file are never in one share. `Err` if `n` is more than the files: a
/// share would read nothing.
pub(crate) fn assign(
    files: &[Listed],
    weight: impl Fn(&Listed) -> u64,
    (i, n): (usize, usize),
) -> Result<Vec<(Listed, Part)>, String> {
    if n > files.len() {
        return Err(format!(
            "share {i}/{n}: {n} shares of a list of {} files, some of which would read \
             nothing: at most {} shares",
            files.len(),
            files.len()
        ));
    }
    // At least a second each: a file never measured still counts.
    let parts = parts(files, &weight, n);
    // (weight, file, part), the longest first, then in the list's order.
    let mut items: Vec<(u64, usize, Part)> = Vec::new();
    for (k, (f, &of)) in files.iter().zip(&parts).enumerate() {
        let w = weight(f).max(1).div_ceil(of);
        items.extend((0..of).map(|index| (w, k, Part { index, of })));
    }
    items.sort_by_key(|&(w, k, part)| (std::cmp::Reverse(w), k, part.index));
    let mut load = vec![0_u64; n];
    // The file each share last took: a file's parts come one after the
    // other, so this is enough to keep two of them apart.
    let mut last = vec![usize::MAX; n];
    let mut mine = Vec::new();
    for (w, k, part) in items {
        // The least loaded that holds no part of this file, the first of
        // them on a tie. A file is in at most `n` parts, as a part is at
        // least the even part (or its file whole).
        let Some(to) = (0..n)
            .filter(|&s| last[s] != k)
            .min_by_key(|&s| (load[s], s))
        else {
            return Err(format!("{} is in more than {n} parts", files[k].url));
        };
        load[to] = load[to].saturating_add(w);
        last[to] = k;
        if to + 1 == i {
            mine.push((k, part));
        }
    }
    mine.sort_by_key(|&(k, part)| (k, part.index));
    Ok(mine
        .into_iter()
        .map(|(k, part)| (files[k].clone(), part))
        .collect())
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
            .map(|i| assign(&files, |f| f.survey, (i, n)).expect("ok"))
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

    #[test]
    fn lists_are_parsed_or_refused_with_why() {
        let text = "# a comment\n\n1 2 30 40 root://a//x # the file x\n0 0 5 6 root://a//y\n";
        let files = parse("list", text).expect("ok");
        assert_eq!(files.len(), 2);
        assert_eq!(
            (
                files[0].refused,
                files[0].undecoded,
                files[0].survey,
                files[0].uproot
            ),
            (1, 2, 30, 40)
        );
        assert_eq!(files[0].url, "root://a//x");
        // The list of before the seconds: three columns.
        assert_eq!(
            parse("list", "0 0 root://a//x").expect_err("refused"),
            "list: not `REFUSED UNDECODED SURVEY UPROOT URL`: 0 0 root://a//x"
        );
        let e = parse("list", "0 0 ten 5 root://a//x").expect_err("refused");
        assert!(e.starts_with("list: ten: "), "{e}");
    }

    /// A file of no seconds still goes to a share, as a second.
    #[test]
    fn a_file_of_no_seconds_counts() {
        let files: Vec<Listed> = [0, 0, 0].into_iter().map(file).collect();
        let shares: Vec<_> = (1..=3)
            .map(|i| assign(&files, |f| f.survey, (i, 3)).expect("ok"))
            .collect();
        assert!(shares.iter().all(|s| s.len() == 1), "{shares:?}");
    }

    /// More shares than files is refused, before anything is allotted.
    #[test]
    fn more_shares_than_files_are_refused() {
        let files: Vec<Listed> = [10, 20].into_iter().map(file).collect();
        let e = assign(&files, |f| f.survey, (1, 1_000_000_000)).expect_err("refused");
        assert!(e.contains("of a list of 2 files"), "{e}");
        assert_eq!(assign(&files, |f| f.survey, (2, 2)).expect("ok").len(), 1);
    }

    /// A share's files come in the list's order, a file's parts in theirs,
    /// and no share holds two parts of one file.
    #[test]
    fn a_share_is_in_the_list_order_with_one_part_of_a_file() {
        let files: Vec<Listed> = [1, 2, 3, 900, 4, 5].into_iter().map(file).collect();
        let n = 3;
        for i in 1..=n {
            let share = assign(&files, |f| f.survey, (i, n)).expect("ok");
            let order: Vec<usize> = share
                .iter()
                .map(|(f, _)| files.iter().position(|g| g.url == f.url).expect("ok"))
                .collect();
            assert!(order.windows(2).all(|w| w[0] < w[1]), "{order:?}");
            assert_eq!(
                share.iter().filter(|(f, _)| f.survey == 900).count(),
                1,
                "{share:?}"
            );
        }
        // Weighed 1 against 900 by its part, a share of short files may
        // be lighter than an even split: each part goes to a share of its
        // own still.
        assert_eq!(parts(&files, |f| f.survey, n)[3], 3);
    }

    #[test]
    fn survey_arguments_are_parsed_or_refused() {
        let args = |a: &[&str]| survey_args(&a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>());
        assert_eq!(
            args(&["--list", "f.txt", "--shard", "3/10"]),
            Ok(Wanted::List {
                path: "f.txt".to_owned(),
                share: (3, 10)
            })
        );
        assert_eq!(
            args(&["--list", "f.txt"]),
            Ok(Wanted::List {
                path: "f.txt".to_owned(),
                share: (1, 1)
            })
        );
        assert_eq!(
            args(&["root://a//x", "root://a//y"]),
            Ok(Wanted::Urls(vec![
                "root://a//x".to_owned(),
                "root://a//y".to_owned()
            ]))
        );
        let e = args(&["--list", "f.txt", "--shard", "11/10"]).expect_err("refused");
        assert!(e.starts_with("share 11/10: not `I/N`"), "{e}");
        let e = args(&["--lists", "f.txt"]).expect_err("refused");
        assert!(e.starts_with("--lists: not understood; usage: "), "{e}");
        let e = args(&["--list", "f.txt", "--shard"]).expect_err("refused");
        assert!(e.starts_with("--list: not understood"), "{e}");
        let e = args(&["root://a//x", "--shard", "1/2"]).expect_err("refused");
        assert!(e.starts_with("--shard: not understood after a URL"), "{e}");
        assert!(args(&[]).expect_err("refused").starts_with("usage: "));
    }
}
