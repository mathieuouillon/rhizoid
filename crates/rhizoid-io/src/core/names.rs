//! Names that are not there, and patterns of names.

/// What to add to the message that there is no `name`: the closest of those
/// there are, or the first few.
pub(crate) fn instead<'n>(name: &str, there: impl IntoIterator<Item = &'n str>) -> String {
    const SHOWN: usize = 5;
    // Names may be many, and long: the first ones are enough to help.
    let mut there: Vec<&str> = there.into_iter().take(10_000).collect();
    there.dedup();
    let wanted = name.to_lowercase();
    let most = (name.chars().count() / 3).max(1);
    let closest = there
        .iter()
        .filter(|n| n.len() <= 256 && name.len() <= 256)
        .filter_map(|n| Some((distance(&wanted, &n.to_lowercase(), most)?, n)))
        .min_by_key(|(d, _)| *d);
    if let Some((_, closest)) = closest {
        return format!("; did you mean `{closest}`?");
    }
    if there.is_empty() {
        return String::new();
    }
    let shown: Vec<String> = there.iter().take(SHOWN).map(|n| format!("`{n}`")).collect();
    let more = there.len().saturating_sub(SHOWN);
    let more = if more > 0 {
        format!(" and {more} more")
    } else {
        String::new()
    };
    format!("; there is {}{more}", shown.join(", "))
}

/// How many letters to add, remove, change, or swap with the next one, to
/// make `b` of `a`, if at most `most`.
fn distance(a: &str, b: &str, most: usize) -> Option<usize> {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let at = |row: &[usize], j: usize| row.get(j).copied().unwrap_or(usize::MAX / 2);
    // The rows of the last two letters of `a`.
    let mut above: Vec<usize> = Vec::new();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.iter().enumerate() {
        let mut next = Vec::with_capacity(row.len());
        next.push(i + 1);
        for (j, y) in b.iter().enumerate() {
            let changed = at(&row, j) + usize::from(x != y);
            let edited = at(&row, j + 1).min(at(&next, j)) + 1;
            let mut best = changed.min(edited);
            let before = |v: &[char], k: usize| k.checked_sub(1).and_then(|k| v.get(k).copied());
            if i > 0 && j > 0 && before(&a, i) == Some(*y) && before(&b, j) == Some(*x) {
                best = best.min(at(&above, j - 1) + 1);
            }
            next.push(best);
        }
        if next.iter().all(|&d| d > most) {
            return None;
        }
        above = core::mem::replace(&mut row, next);
    }
    row.last().copied().filter(|&d| d <= most)
}

/// Whether a name is a pattern: `*` stands for any letters, `?` for one.
pub(crate) fn is_pattern(name: &str) -> bool {
    name.contains(['*', '?'])
}

/// Whether `name` is one of those `pattern` stands for.
pub(crate) fn matches(pattern: &str, name: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let name: Vec<char> = name.chars().collect();
    let (mut i, mut j) = (0, 0);
    // The last `*`, and where what it stands for ends.
    let mut star: Option<(usize, usize)> = None;
    while let Some(&letter) = name.get(j) {
        match pattern.get(i) {
            Some('*') => {
                star = Some((i, j));
                i += 1;
            }
            Some(&wanted) if wanted == '?' || wanted == letter => {
                i += 1;
                j += 1;
            }
            _ => {
                let Some((at, end)) = star else {
                    return false;
                };
                star = Some((at, end + 1));
                i = at + 1;
                j = end + 1;
            }
        }
    }
    pattern
        .get(i..)
        .is_none_or(|rest| rest.iter().all(|&c| c == '*'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_closest_name_is_suggested() {
        let there = ["met", "Muon_pt", "Muon_eta", "run"];
        assert_eq!(instead("Met", there), "; did you mean `met`?");
        assert_eq!(instead("muon_pt", there), "; did you mean `Muon_pt`?");
        assert_eq!(instead("Muon_phi", there), "; did you mean `Muon_pt`?");
        assert_eq!(
            instead("jets", there),
            "; there is `met`, `Muon_pt`, `Muon_eta`, `run`"
        );
        assert_eq!(instead("x", []), "");
        let many: Vec<String> = (0..7).map(|i| format!("branch{i}{i}{i}")).collect();
        assert_eq!(
            instead("x", many.iter().map(String::as_str)),
            "; there is `branch000`, `branch111`, `branch222`, `branch333`, `branch444` and 2 more"
        );
    }

    #[test]
    fn distances_are_those_of_edits() {
        assert_eq!(distance("kitten", "sitting", 5), Some(3));
        assert_eq!(distance("kitten", "sitting", 2), None);
        assert_eq!(distance("", "ab", 2), Some(2));
        assert_eq!(distance("ab", "", 2), Some(2));
        assert_eq!(distance("same", "same", 0), Some(0));
        assert_eq!(distance("eat", "eta", 2), Some(1));
        assert_eq!(distance("abcd", "badc", 2), Some(2));
    }

    #[test]
    fn patterns_match_whole_names() {
        for (pattern, name) in [
            ("Muon_*", "Muon_pt"),
            ("*", ""),
            ("*_pt", "Jet_pt"),
            ("M*n_*t?", "Muon_eta"),
            ("a*b*c", "aXbYbZc"),
            ("x[3]", "x[3]"),
        ] {
            assert!(matches(pattern, name), "{pattern} {name}");
        }
        for (pattern, name) in [
            ("Muon_*", "Jet_pt"),
            ("?", ""),
            ("?", "ab"),
            ("*_pt", "Jet_pt2"),
            ("a*b*c", "aXc"),
            ("", "a"),
        ] {
            assert!(!matches(pattern, name), "{pattern} {name}");
        }
        assert!(is_pattern("a*") && is_pattern("?") && !is_pattern("x[3]"));
    }

    /// A name of nine letters may be three edits from the one suggested.
    #[test]
    fn longer_names_allow_more_edits() {
        assert_eq!(
            instead("abcdefghi", ["abcdefgXY"]),
            "; did you mean `abcdefgXY`?"
        );
    }

    /// Names past 256 bytes are not compared, whichever of the two it is.
    #[test]
    fn names_too_long_are_not_compared() {
        let name = "a".repeat(256);
        let long = "a".repeat(257);
        assert_eq!(
            instead(&name, [long.as_str()]),
            format!("; there is `{long}`")
        );
        assert_eq!(
            instead(&name, ["a".repeat(255).as_str()]),
            format!("; did you mean `{}`?", "a".repeat(255))
        );
    }

    /// Two letters are swapped at one edit only where each is the other.
    #[test]
    fn swaps_are_of_letters_each_the_other() {
        assert_eq!(distance("xa", "ay", 2), Some(2));
    }
}
