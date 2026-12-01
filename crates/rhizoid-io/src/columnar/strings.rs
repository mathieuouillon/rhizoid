//! Strings packed in one buffer.

use core::fmt;

/// Strings, one after the other in one buffer: what a column of strings
/// holds.
///
/// ```
/// use rhizoid_io::columnar::Strings;
///
/// let mut names = Strings::from(["mu", "e"]);
/// names.push("tau");
/// assert_eq!(names.get(1), Some("e"));
/// assert_eq!(names.iter().collect::<Vec<_>>(), ["mu", "e", "tau"]);
/// ```
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Strings {
    text: String,
    /// Where each string ends in `text`: on character boundaries, in order.
    ends: Vec<usize>,
}

impl Strings {
    /// No strings.
    pub fn new() -> Self {
        Self::default()
    }

    /// No strings, with room for `n`.
    pub(crate) fn with_capacity(n: usize) -> Self {
        Self {
            text: String::new(),
            ends: Vec::with_capacity(n),
        }
    }

    /// The strings that end at `ends` in `bytes`, one after the other.
    /// Invalid UTF-8 is replaced; an end past the bytes, or before the
    /// last one, is cut to what there is.
    pub(crate) fn from_bytes(bytes: Vec<u8>, ends: Vec<usize>) -> Self {
        // All valid, as strings nearly always are: kept as they come.
        let bytes = match String::from_utf8(bytes) {
            Ok(text) => {
                let in_order = ends.windows(2).all(|w| matches!(w, [a, b] if a <= b));
                let whole = ends.last().is_none_or(|&end| end == text.len());
                if in_order && whole && ends.iter().all(|&end| text.is_char_boundary(end)) {
                    return Self { text, ends };
                }
                text.into_bytes()
            }
            Err(e) => e.into_bytes(),
        };
        let mut out = Self::with_capacity(ends.len());
        let mut from = 0;
        for end in ends {
            out.push_bytes(bytes.get(from..end).unwrap_or_default());
            from = end;
        }
        out
    }

    /// Adds a string.
    pub fn push(&mut self, s: &str) {
        self.text.push_str(s);
        self.ends.push(self.text.len());
    }

    /// Adds a string as a file stores it: invalid UTF-8 is replaced.
    pub(crate) fn push_bytes(&mut self, bytes: &[u8]) {
        self.push(&String::from_utf8_lossy(bytes));
    }

    /// The number of strings.
    pub fn len(&self) -> usize {
        self.ends.len()
    }

    /// Whether there are none.
    pub fn is_empty(&self) -> bool {
        self.ends.is_empty()
    }

    /// Where string `i` starts in the text; where the last one ends, for
    /// the string after it.
    fn start(&self, i: usize) -> usize {
        i.checked_sub(1)
            .and_then(|before| self.ends.get(before))
            .copied()
            .unwrap_or(0)
    }

    /// String `i`.
    pub fn get(&self, i: usize) -> Option<&str> {
        let end = *self.ends.get(i)?;
        self.text.get(self.start(i)..end)
    }

    /// The strings, in order.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = &str> + '_ {
        (0..self.len()).map(|i| self.get(i).unwrap_or_default())
    }

    /// All of them, back to back.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// How many bytes strings `range` take together.
    pub(crate) fn bytes(&self, range: &core::ops::Range<usize>) -> usize {
        self.start(range.end.min(self.len()))
            .saturating_sub(self.start(range.start))
    }

    /// Strings `range`, of those there are.
    pub(crate) fn slice(&self, range: core::ops::Range<usize>) -> Self {
        let end = range.end.min(self.len());
        let first = self.start(range.start.min(end));
        let text = self.text.get(first..self.start(end)).unwrap_or_default();
        Self {
            text: text.to_owned(),
            ends: self
                .ends
                .get(range.start.min(end)..end)
                .unwrap_or_default()
                .iter()
                .map(|e| e - first)
                .collect(),
        }
    }

    /// Adds all of `other`.
    pub(crate) fn append(&mut self, other: &Self) {
        let before = self.text.len();
        self.text.push_str(&other.text);
        self.ends.extend(other.ends.iter().map(|e| before + e));
    }
}

impl fmt::Debug for Strings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

impl<S: AsRef<str>> Extend<S> for Strings {
    fn extend<I: IntoIterator<Item = S>>(&mut self, strings: I) {
        for s in strings {
            self.push(s.as_ref());
        }
    }
}

impl<S: AsRef<str>> FromIterator<S> for Strings {
    fn from_iter<I: IntoIterator<Item = S>>(strings: I) -> Self {
        let mut out = Self::new();
        out.extend(strings);
        out
    }
}

impl<S: AsRef<str>, const N: usize> From<[S; N]> for Strings {
    fn from(strings: [S; N]) -> Self {
        strings.into_iter().collect()
    }
}

impl<S: AsRef<str>> From<Vec<S>> for Strings {
    fn from(strings: Vec<S>) -> Self {
        strings.into_iter().collect()
    }
}

impl<'a> IntoIterator for &'a Strings {
    type Item = &'a str;
    type IntoIter = Box<dyn ExactSizeIterator<Item = &'a str> + 'a>;
    fn into_iter(self) -> Self::IntoIter {
        Box::new(self.iter())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strings_are_found_where_they_are() {
        let s = Strings::from(["a", "", "é€", "bc"]);
        assert_eq!((s.len(), s.is_empty()), (4, false));
        assert_eq!(s.text(), "aé€bc");
        assert_eq!(s.get(2), Some("é€"));
        assert_eq!(s.get(1), Some(""));
        assert_eq!(s.get(4), None);
        assert_eq!(s.iter().len(), 4);
        assert_eq!((&s).into_iter().collect::<Vec<_>>(), ["a", "", "é€", "bc"]);
        assert_eq!(format!("{s:?}"), r#"["a", "", "é€", "bc"]"#);
        assert_eq!(s.bytes(&(0..4)), 8);
        assert_eq!(s.bytes(&(1..3)), 5);
        assert_eq!(s.slice(1..3), Strings::from(["", "é€"]));
        assert_eq!(s.slice(3..9), Strings::from(["bc"]));
        assert_eq!(s.slice(7..9), Strings::new());
        let mut two = s.slice(0..2);
        two.append(&s.slice(2..4));
        assert_eq!(two, s);
        assert_eq!(Strings::from(vec!["x".to_owned()]).get(0), Some("x"));
        assert!(Strings::new().is_empty());
    }

    /// Bytes of a file: whatever they and the ends are.
    #[test]
    fn bytes_become_strings() {
        let of = |bytes: &[u8], ends: &[usize]| Strings::from_bytes(bytes.to_vec(), ends.to_vec());
        assert_eq!(of(b"abc", &[1, 1, 3]), Strings::from(["a", "", "bc"]));
        assert_eq!(of(b"", &[]), Strings::new());
        // Invalid, split inside a character, cut short, backwards, long.
        assert_eq!(of(b"a\xFFb", &[2, 3]), Strings::from(["a\u{FFFD}", "b"]));
        assert_eq!(
            of("é".as_bytes(), &[1, 2]),
            Strings::from(["\u{FFFD}", "\u{FFFD}"])
        );
        assert_eq!(of(b"abc", &[1, 9]), Strings::from(["a", ""]));
        assert_eq!(of(b"abc", &[2, 1, 3]), Strings::from(["ab", "", "bc"]));
        assert_eq!(of(b"abc", &[2]), Strings::from(["ab"]));
    }
}
