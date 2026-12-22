//! What ROOT makes of a formula when it builds a `TF1` from it, as ROOT
//! 6.42 does it: its shortcuts expanded (`gaus`, `expo`, `polN`, …),
//! powers rewritten and linear parts split (`TFormula::PreProcessFormula`),
//! the parameters found, numbered ones named (`TFormula::ExtractFunctors`),
//! and the parameters of a shortcut alone named
//! (`TFormula::SetPredefinedParamNames`).
//!
//! ROOT rewrites the text of the formula step by step; this follows its
//! steps on the same text, so that what is written is what ROOT writes,
//! byte for byte. Where ROOT would rewrite a formula into something else
//! than what it says (a shortcut inside a longer name, `pol1` replaced
//! inside `pol10`), or complain when it reads it back, the formula is
//! refused instead, saying what to write.

use std::collections::BTreeSet;
use std::fmt::Write as _;

/// `TFormula::kNotGlobal`: the formula is not in ROOT's list of functions.
pub(super) const NOT_GLOBAL: u32 = 0x400;
/// `TFormula::kNormalized`: a normalized shortcut (`gausn`) is in it.
const NORMALIZED: u32 = 0x4000;
/// `TFormula::kLinear`: a polynomial alone (`pol2`), or linear parts.
const LINEAR: u32 = 0x1_0000;

/// A formula as ROOT stores it in a `TFormula`.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Formula {
    /// `fFormula`: the expression rewritten, numbered parameters named.
    pub(super) text: String,
    /// The parameter names, in the order of their values.
    pub(super) names: Vec<String>,
    /// `fNdim`: 1 if the formula uses x, 0 if it is a constant.
    pub(super) ndim: i32,
    /// `fBits`: [`NOT_GLOBAL`], and whether it is normalized or linear.
    pub(super) bits: u32,
    /// `fNumber`: which shortcut the formula is alone (100 for `gaus`,
    /// 300 + N for `polN`, …), else 0.
    pub(super) number: i32,
    /// `fLinearParts`: each part of a linear formula (`x++sin(x)`), a
    /// formula of its own, with its expression (its title).
    pub(super) linear_parts: Vec<(String, Formula)>,
}

/// Why an expression is refused: it is empty (or `{}`, which ROOT takes
/// as no formula).
const EMPTY: &str = "is empty: a function needs an expression, such as `[0]*x+[1]`";

/// What ROOT reads in an expression: the formula it stores, or why
/// rhizoid refuses it (to follow "the formula `…`"). `count` is the number
/// of values given, which bounds the parameters a shortcut or `[N]` makes.
pub(super) fn parse(expression: &str, count: usize) -> Result<Formula, String> {
    if expression.bytes().all(|b| b == b' ') {
        return Err(EMPTY.into());
    }
    balanced(expression)?;
    check_brackets(expression)?;
    let mut steps = Steps::default();
    let mut f = Text(expression.as_bytes().to_vec());
    // `TFormula::PreProcessFormula`, in its order.
    f.replace_all(b"**", b"^");
    f.replace_all(b"++", b"@");
    f.replace_all(b" ", b"");
    braces(&f)?;
    operators(&f)?;
    steps.pol_n(&mut f, count)?;
    steps.parametrized(&mut f, count)?;
    // `HandleParamRanges` finds no range (`check_brackets` refuses them),
    // and `HandleFunctionArguments` nothing to rewrite: what it rewrites,
    // a shortcut with arguments, `parametrized` refuses.
    if f.contains(b"@") && f.contains(b"^") {
        return Err(
            "has linear parts (`++`) and a power (`^` or `**`), which ROOT 6.42 cannot read \
             together (it splits the power): write the power as a product, as `x*x`"
                .into(),
        );
    }
    exponentiation(&mut f)?;
    let parts = steps.linear(&mut f)?;
    f.replace_all(b"--", b"- -");
    f.replace_all(b"++", b"+ +");
    left_unexpanded(&f)?;
    let text = String::from_utf8(f.0)
        .map_err(|_| "is not valid UTF-8 once ROOT rewrites it".to_owned())?;
    // Linear parts make a parameter each: counted when the values are.
    let scanned = scan(&text, count.max(parts.len()))?;
    // `PrepareFormula` stores the formula without braces.
    let unbraced = scanned.formula.replace(['{', '}'], "");
    let (formula, names) = predefined_names(steps.number, unbraced, scanned.names)?;
    let linear_parts = parts
        .into_iter()
        .map(|part| parse(&part, 0).map(|formula| (part, formula)))
        .collect::<Result<_, _>>()?;
    let mut bits = NOT_GLOBAL;
    if steps.normalized {
        bits |= NORMALIZED;
    }
    if steps.linear {
        bits |= LINEAR;
    }
    Ok(Formula {
        text: formula,
        names,
        ndim: i32::from(scanned.uses_x),
        bits,
        number: steps.number,
        linear_parts,
    })
}

/// The names in the order ROOT keeps them in `TFormula::fParams`
/// (`TFormulaParamOrder`): numbered ones (`p2`, `2`) by number first, then
/// the others by their bytes, each with the index of its value.
pub(super) fn root_order(names: &[String]) -> Vec<(&str, usize)> {
    let mut ordered: Vec<(&str, usize)> = names.iter().map(String::as_str).zip(0..).collect();
    ordered.sort_by_key(|(name, _)| order_key(name));
    ordered
}

/// The key `TFormulaParamOrder` sorts by.
fn order_key(name: &str) -> (bool, u64, &[u8]) {
    let digits = name.strip_prefix('p').unwrap_or(name);
    if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
        (false, digits.parse().unwrap_or(u64::MAX), b"")
    } else {
        (true, 0, name.as_bytes())
    }
}

/// Why `[]` is refused.
const EMPTY_NAME: &str = "has an empty parameter name `[]` (a lambda expression?): rhizoid \
                          writes formulas only; name each parameter, as `[0]` or `[name]`";

/// Refuses parameters ROOT would rewrite before it reads them: names with
/// what ROOT rewrites everywhere (`**`, `--`, `++`) or reads as a power,
/// and ranges of parameters, which ROOT writes out (`[0..2]`).
fn check_brackets(expression: &str) -> Result<(), String> {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let mut rest = expression;
    while let Some(open) = rest.find('[') {
        let after = rest.get(open + 1..).unwrap_or_default();
        // `balanced` has refused a `[` left open.
        let Some(len) = after.find(']') else {
            return Ok(());
        };
        let raw = after.get(..len).unwrap_or_default();
        let name: String = raw.chars().filter(|&c| c != ' ').collect();
        // Before `braces`, which a lambda's body would meet first.
        if name.is_empty() {
            return Err(EMPTY_NAME.into());
        }
        if let Some((lo, hi)) = name.split_once("..")
            && digits(lo)
            && digits(hi)
        {
            return Err(format!(
                "has a range of parameters `[{raw}]`: write each parameter, `[{lo}]`, …, `[{hi}]`"
            ));
        }
        if let Some(op) = ["**", "--", "++", "^", "@"]
            .into_iter()
            .find(|op| name.contains(op))
        {
            return Err(format!(
                "has a parameter name `[{raw}]` with `{op}`, which ROOT rewrites: name it without"
            ));
        }
        rest = after.get(len + 1..).unwrap_or_default();
    }
    Ok(())
}

/// Up to 12 characters of `s` on each side of the byte `at`: what a
/// message quotes of where something is wrong.
fn around(s: &str, at: usize) -> String {
    let before: String = {
        let head = s.get(..at).unwrap_or_default();
        let mut tail: Vec<char> = head.chars().rev().take(12).collect();
        tail.reverse();
        tail.into_iter().collect()
    };
    let after: String = s.get(at..).unwrap_or_default().chars().take(13).collect();
    format!("{before}{after}")
}

/// Refuses brackets that do not match, as `TFormula`'s `isBalanced`
/// finds them: `(`, `[` and `{`, closed in the order opened, and `"`,
/// which a second `"` closes. Brackets inside a string count too. ROOT
/// 6.42 crashes on a bracket that closes nothing (`gaus)`, `x)`), when it
/// builds the function and when it reads it, and does not compile one left
/// open.
fn balanced(expression: &str) -> Result<(), String> {
    let mut open: Vec<(char, usize)> = Vec::new();
    for (i, c) in expression.char_indices() {
        match c {
            '"' if open.last().is_some_and(|&(o, _)| o == '"') => {
                open.pop();
            }
            '(' | '[' | '{' | '"' => open.push((c, i)),
            ')' | ']' | '}' => {
                let opening = match c {
                    ')' => '(',
                    ']' => '[',
                    _ => '{',
                };
                match open.last() {
                    Some(&(o, _)) if o == opening => {
                        open.pop();
                    }
                    Some(&(o, at)) => {
                        let strings = if o == '"' {
                            " (ROOT counts brackets in strings too)"
                        } else {
                            ""
                        };
                        return Err(format!(
                            "has a `{c}` where the `{o}` of `{}` is still open: close \
                             brackets in the order they are opened{strings}",
                            around(expression, at)
                        ));
                    }
                    None => {
                        return Err(format!(
                            "has a `{c}` that closes nothing, in `{}`, on which ROOT 6.42 \
                             crashes: remove it, or open it with `{opening}`",
                            around(expression, i)
                        ));
                    }
                }
            }
            _ => {}
        }
    }
    // A bracket in a string that is closed (`x+"("`) leaves the closing
    // `"` on top: what is not closed is the bracket under it.
    let in_string = open.iter().any(|&(o, _)| o == '"');
    let unclosed = open
        .iter()
        .rev()
        .find(|&&(o, _)| o != '"')
        .or_else(|| open.last());
    match unclosed {
        None => Ok(()),
        Some(&(o, at)) => {
            let rest: String = expression
                .get(at..)
                .unwrap_or_default()
                .chars()
                .take(24)
                .collect();
            if o == '"' {
                return Err(format!("has a `\"` not closed: `{rest}`"));
            }
            let closing = match o {
                '(' => ')',
                '[' => ']',
                _ => '}',
            };
            let strings = if in_string {
                " (ROOT counts brackets in strings too)"
            } else {
                ""
            };
            Err(format!(
                "has a `{o}` not closed by `{closing}`: `{rest}`{strings}"
            ))
        }
    }
}

/// Refuses braces anywhere but around the whole expression (`{x*2}`,
/// `{{x}}`), and a comma at the top of those. ROOT 6.42 compiles the
/// braces as C++ when it builds the function (`{x}+1` is not C++, nor is
/// `{x,1}` a number), and stores the formula without them, so that what it
/// reads from the file is another formula (`x+1`, `x,1`). `f` is the
/// formula without spaces, its brackets balanced.
fn braces(f: &Text) -> Result<(), String> {
    let bytes = f.0.as_slice();
    // Where each bracket closes, by depth: the outer braces are those whose
    // `{` closes at the end.
    let closes_at_end = |s: &[u8]| {
        let mut depth: usize = 0;
        for (i, &b) in s.iter().enumerate() {
            match b {
                b'(' | b'[' | b'{' => depth += 1,
                b')' | b']' | b'}' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return i + 1 == s.len();
                    }
                }
                _ => {}
            }
        }
        false
    };
    let mut inner = bytes;
    while inner.first() == Some(&b'{') && closes_at_end(inner) {
        inner = inner
            .get(1..inner.len().saturating_sub(1))
            .unwrap_or_default();
    }
    let outer = (bytes.len() - inner.len()) / 2;
    let text = String::from_utf8_lossy(bytes);
    if let Some(i) = inner.iter().position(|&b| b == b'{' || b == b'}') {
        return Err(format!(
            "has braces inside the expression, in `{}`: ROOT 6.42 compiles them as C++ when \
             it builds the function, and stores the formula without them, so that it reads \
             another formula from the file: write parentheses, or nothing, in their place",
            around(&text, outer + i)
        ));
    }
    if inner.is_empty() {
        return Err(EMPTY.into());
    }
    if outer > 0
        && separators(inner)
            .iter()
            .any(|&i| inner.get(i) == Some(&b','))
    {
        return Err(format!(
            "has a comma in the braces around it, `{text}`, which ROOT 6.42 does not compile, \
             and reads from the file without them, as another formula: write it without braces"
        ));
    }
    Ok(())
}

/// Why linear parts are refused: one is empty.
const EMPTY_LINEAR_PART: &str =
    "has an empty linear part (`++` at an end, or twice): give each part, as `x++x*x`";

/// An operator of a formula, as C++ reads it once ROOT has rewritten
/// `**` (`^`) and `++` (`@`): its text, and whether it may come before a
/// value alone (`-x`, `!x`).
fn operator_at(f: &Text, i: isize) -> Option<(&'static str, bool)> {
    const TWO: [&str; 9] = ["&&", "||", "<=", ">=", "==", "!=", "<<", ">>", "?:"];
    let pair = [f.at(i), f.at(i + 1)];
    if let Some(op) = TWO.into_iter().find(|op| op.as_bytes() == pair) {
        return Some((op, false));
    }
    let one = match f.at(i) {
        b'+' => ("+", true),
        b'-' => ("-", true),
        b'!' => ("!", true),
        b'*' => ("*", false),
        b'/' => ("/", false),
        b'%' => ("%", false),
        b'^' => ("^", false),
        b'<' => ("<", false),
        b'>' => (">", false),
        b'|' => ("|", false),
        b'&' => ("&", false),
        b'?' => ("?", false),
        b'=' => ("=", false),
        b'@' => ("++", false),
        // A `:` alone, that of `c?a:b`; `::` is in names (`TMath::Pi`).
        b':' if f.at(i - 1) != b':' && f.at(i + 1) != b':' => (":", false),
        _ => return None,
    };
    Some(one)
}

/// Why a `)`, `}` or `,` is refused where a value is expected: after an
/// operator (`x*)`), a comma (`f(x,)`) or `++` (`sin(x++)`). `context` is
/// where, quoted.
fn nothing_after(after: &str, context: &str) -> String {
    match after {
        "++" => EMPTY_LINEAR_PART.into(),
        "" | "(" | "," => {
            format!("has an empty argument, in `{context}`: give each argument, or none")
        }
        "^" => format!(
            "has `^` (or `**`) with no value after it, in `{context}`: give what it applies to"
        ),
        op => format!("has `{op}` with no value after it, in `{context}`: give what it applies to"),
    }
}

/// Why a power is refused that starts with `!`, with two signs or with a
/// sign and `(`: ROOT takes one sign at most into a power, then ends it at
/// the next operator, and skips a `(` just after the sign. `context` is
/// where, quoted.
fn power_cut(context: &str) -> String {
    format!(
        "has a power that starts with `!`, with two signs or with a sign and `(`, in \
         `{context}`, where ROOT 6.42 ends the power too early (`x^-(x+1)` is `pow(x,-(x)+1)` \
         to it): put the whole power in parentheses, as `x^(-(x+1))`"
    )
}

/// Refuses an operator without a value on each side it needs one, and an
/// empty argument or pair of parentheses: what C++ does not compile
/// (`x+`, `*x`, `x+*2`, `max(x,)`, `x*()`), and what ROOT rewrites into
/// something else (`2^^^3`, which it makes `pow(2,pow(pow(,,3)))`). `f`
/// is the formula once ROOT has rewritten `**`, `++` and taken the spaces
/// out, its brackets balanced.
fn operators(f: &Text) -> Result<(), String> {
    let text = String::from_utf8_lossy(&f.0).into_owned();
    // Quoted as written, but for its spaces.
    let at = |i: isize| around(&text, usize::try_from(i).unwrap_or(0)).replace('@', "++");
    let shown = |op: &str| {
        if op == "^" {
            "`^` (or `**`)".to_owned()
        } else {
            format!("`{op}`")
        }
    };
    // Whether a value is expected next, and the operator, comma or
    // bracket that makes it so.
    let mut expect: Option<&str> = Some("");
    // Whether the last operator is a sign just after `^`.
    let mut power_sign = false;
    let mut i: isize = 0;
    while i < f.len() {
        let c = f.at(i);
        let after_power_sign = std::mem::take(&mut power_sign);
        if c == b'"' || c == b'[' {
            // A string, or a parameter name or index: one value.
            let close = if c == b'"' { b'"' } else { b']' };
            let end = f.find(close, i + 1);
            i = if end == NPOS { f.len() } else { end + 1 };
            expect = None;
        } else if c == b'(' && after_power_sign {
            return Err(power_cut(&at(i)));
        } else if c == b'(' && f.at(i + 1) == b')' {
            // `f()`, a call without arguments, is a value; `{}` is refused
            // by `braces`.
            if expect.is_some() {
                return Err(format!(
                    "has `()` with nothing in it, in `{}`: give what goes inside",
                    at(i)
                ));
            }
            i += 2;
            expect = None;
        } else if c == b'(' || c == b'{' {
            i += 1;
            expect = Some("(");
        } else if c == b')' || c == b'}' || c == b',' {
            if let Some(after) = expect {
                return Err(nothing_after(after, &at(i)));
            }
            i += 1;
            expect = (c == b',').then_some(",");
        } else if let Some((op, unary)) = operator_at(f, i) {
            let len = if op == "++" {
                1
            } else {
                isize::try_from(op.len()).unwrap_or(1)
            };
            match expect {
                // `x^!x` is `pow(x,)!x` to ROOT, and `x^--x` is
                // `pow(x,-)-x`.
                Some("^") if op == "!" => return Err(power_cut(&at(i))),
                Some(_) if unary && after_power_sign => return Err(power_cut(&at(i))),
                // `-x`, `x*-2`, `!x`.
                Some(_) if unary => {}
                Some(_) if op == "++" => return Err(EMPTY_LINEAR_PART.into()),
                Some(_) => {
                    return Err(format!(
                        "has {} with no value before it, in `{}`: give what it applies to",
                        shown(op),
                        at(i)
                    ));
                }
                None if op == "!" => {
                    return Err(format!(
                        "has `!` after a value, in `{}`: `!` comes before what it negates",
                        at(i)
                    ));
                }
                None => {}
            }
            power_sign = expect == Some("^") && matches!(op, "+" | "-");
            i += len;
            expect = Some(op);
        } else {
            // A byte of a name or a number: a value.
            i += 1;
            expect = None;
        }
    }
    match expect {
        None => Ok(()),
        Some("++") => Err(EMPTY_LINEAR_PART.into()),
        Some(op) => Err(format!(
            "ends with {}, with no value after it: give what it applies to",
            shown(op)
        )),
    }
}

/// `TString`'s "not found", and a position before the start.
const NPOS: isize = -1;

/// The text of a formula as ROOT handles it: bytes, positions that may
/// run off either end (`TString` operations, made total).
#[derive(Debug)]
struct Text(Vec<u8>);

impl Text {
    fn len(&self) -> isize {
        isize::try_from(self.0.len()).unwrap_or(isize::MAX)
    }

    /// The byte at `i`, or 0 off the text (`TString`'s terminating 0).
    fn at(&self, i: isize) -> u8 {
        usize::try_from(i)
            .ok()
            .and_then(|i| self.0.get(i))
            .copied()
            .unwrap_or(0)
    }

    /// `TString::Index`: where `pat` is first, from `from` on.
    fn index(&self, pat: &[u8], from: isize) -> isize {
        let Ok(from) = usize::try_from(from) else {
            return NPOS;
        };
        self.0
            .get(from..)
            .and_then(|rest| rest.windows(pat.len().max(1)).position(|w| w == pat))
            .and_then(|i| isize::try_from(i + from).ok())
            .unwrap_or(NPOS)
    }

    fn find(&self, b: u8, from: isize) -> isize {
        self.index(&[b], from)
    }

    /// `TString::Last`.
    fn last(&self, b: u8) -> isize {
        self.0
            .iter()
            .rposition(|&c| c == b)
            .and_then(|i| isize::try_from(i).ok())
            .unwrap_or(NPOS)
    }

    fn contains(&self, pat: &[u8]) -> bool {
        self.index(pat, 0) != NPOS
    }

    /// `TString::operator()(start, len)`: empty unless `start` is in the
    /// text and `len` is not negative, cut at the end.
    fn sub(&self, start: isize, len: isize) -> Vec<u8> {
        if start < 0 || start >= self.len() || len < 0 {
            return Vec::new();
        }
        let end = start.saturating_add(len).min(self.len());
        match (usize::try_from(start), usize::try_from(end)) {
            (Ok(s), Ok(e)) => self.0.get(s..e).unwrap_or_default().to_vec(),
            _ => Vec::new(),
        }
    }

    /// `TString::ReplaceAll`: every `pat`, left to right.
    fn replace_all(&mut self, pat: &[u8], rep: &[u8]) {
        if pat.is_empty() || !self.contains(pat) {
            return;
        }
        let mut out = Vec::with_capacity(self.0.len());
        let mut i = 0;
        while i < self.0.len() {
            if self.0.get(i..).is_some_and(|r| r.starts_with(pat)) {
                out.extend_from_slice(rep);
                i += pat.len();
            } else {
                out.extend(self.0.get(i).copied());
                i += 1;
            }
        }
        self.0 = out;
    }

    /// `TString::Replace(pos, n, rep)`: `n` bytes from `pos`, cut at the
    /// end.
    fn replace(&mut self, pos: isize, n: usize, rep: &[u8]) {
        let Ok(pos) = usize::try_from(pos) else {
            return;
        };
        let pos = pos.min(self.0.len());
        let end = pos.saturating_add(n).min(self.0.len());
        self.0.splice(pos..end, rep.iter().copied());
    }

    /// `TFormula::IsAParameterName`: whether `pos` is inside `[…]`.
    fn is_a_parameter_name(&self, pos: isize) -> bool {
        if pos == 0 || pos == self.len() - 1 {
            return false;
        }
        let mut i = pos - 1;
        loop {
            if i < 0 {
                return false;
            }
            match self.at(i) {
                b']' => return false,
                b'[' => break,
                _ => i -= 1,
            }
        }
        let mut i = pos + 1;
        while i < self.len() {
            if self.at(i) == b']' {
                return true;
            }
            i += 1;
        }
        false
    }

    /// `TFormula::IsScientificNotation`: whether `i` is the `e` of `2e-3`.
    fn is_scientific(&self, i: isize) -> bool {
        matches!(self.at(i), b'e' | b'E')
            && i > 0
            && i < self.len() - 1
            && (self.at(i - 1).is_ascii_digit() || self.at(i - 1) == b'.')
            && (self.at(i + 1).is_ascii_digit() || matches!(self.at(i + 1), b'+' | b'-'))
    }

    /// The name around `pos`, and what follows it in parentheses: what a
    /// message quotes.
    fn token(&self, pos: isize) -> String {
        let mut start = pos;
        while start > 0 && is_name_char(self.at(start - 1)) {
            start -= 1;
        }
        let mut end = pos;
        while end < self.len() && is_name_char(self.at(end)) {
            end += 1;
        }
        if self.at(end) == b'(' {
            let close = self.find(b')', end);
            if close != NPOS {
                end = close + 1;
            }
        }
        String::from_utf8_lossy(&self.sub(start, end - start)).into_owned()
    }
}

/// What ROOT records while it rewrites a formula.
#[derive(Debug, Default)]
struct Steps {
    /// `fNumber`.
    number: i32,
    normalized: bool,
    linear: bool,
}

/// Why a shortcut is refused: where ROOT reads it but does not expand it
/// as it is written.
fn cannot_expand(token: &str, shortcut: &str) -> String {
    format!(
        "uses `{token}`, where ROOT reads its shortcut `{shortcut}` but does not expand it as \
         written: write a shortcut alone, as `gaus`, `gausn` or `pol2`, or numbered in a sum, \
         as `gaus(0)+expo(3)` (the number is that of its first parameter), or write the \
         function out with its parameters in brackets"
    )
}

/// Why a shortcut is refused: its parameters go beyond the values given.
fn too_many(token: &str, made: i64, count: usize) -> String {
    format!(
        "has `{token}`, so at least {made} parameters, got {}: give one value per parameter",
        super::plural(count, "value")
    )
}

/// Why a variable is refused.
fn not_x(name: &str) -> String {
    format!("uses `{name}`: a TF1 is a function of x alone (`x` or `x[0]`)")
}

/// `atoi`: a number at the start, with its sign; refused past `i32`.
fn atoi(s: &[u8]) -> Result<i32, String> {
    let (negative, digits) = match s.first() {
        Some(b'-') => (true, s.get(1..).unwrap_or_default()),
        Some(b'+') => (false, s.get(1..).unwrap_or_default()),
        _ => (false, s),
    };
    let mut n: i64 = 0;
    for &d in digits.iter().take_while(|d| d.is_ascii_digit()) {
        n = n * 10 + i64::from(d - b'0');
        if n > i64::from(i32::MAX) {
            return Err(format!(
                "numbers a shortcut's parameters from `{}`, beyond ROOT's 2147483647",
                String::from_utf8_lossy(s)
            ));
        }
    }
    let n = if negative { -n } else { n };
    i32::try_from(n).map_err(|_| "numbers a parameter beyond ROOT's 2147483647".to_owned())
}

/// The parametrized functions of `TFormula::FillParametrizedFunctions`, in
/// the order of its map: name, dimension, body, normalized body (empty if
/// none). `{V0}` is the variable, `[N]` the parameter N after the first.
const PARAMETRIZED: [(&str, i32, &str, &str); 21] = [
    (
        "bigaus",
        2,
        "[0]*ROOT::Math::bigaussian_pdf({V0},{V1},[2],[4],[5],[1],[3])",
        "[0]*ROOT::Math::bigaussian_pdf({V0},{V1},[2],[4],[5],[1],[3])",
    ),
    (
        "breitwigner",
        1,
        "[0]*ROOT::Math::breitwigner_pdf({V0},[2],[1])",
        "[0]*ROOT::Math::breitwigner_pdf({V0},[2],[4],[1])",
    ),
    ("cheb0", 1, "ROOT::Math::Chebyshev0({V0},[0])", ""),
    ("cheb1", 1, "ROOT::Math::Chebyshev1({V0},[0],[1])", ""),
    (
        "cheb10",
        1,
        "ROOT::Math::Chebyshev10({V0},[0],[1],[2],[3],[4],[5],[6],[7],[8],[9],[10])",
        "",
    ),
    ("cheb2", 1, "ROOT::Math::Chebyshev2({V0},[0],[1],[2])", ""),
    (
        "cheb3",
        1,
        "ROOT::Math::Chebyshev3({V0},[0],[1],[2],[3])",
        "",
    ),
    (
        "cheb4",
        1,
        "ROOT::Math::Chebyshev4({V0},[0],[1],[2],[3],[4])",
        "",
    ),
    (
        "cheb5",
        1,
        "ROOT::Math::Chebyshev5({V0},[0],[1],[2],[3],[4],[5])",
        "",
    ),
    (
        "cheb6",
        1,
        "ROOT::Math::Chebyshev6({V0},[0],[1],[2],[3],[4],[5],[6])",
        "",
    ),
    (
        "cheb7",
        1,
        "ROOT::Math::Chebyshev7({V0},[0],[1],[2],[3],[4],[5],[6],[7])",
        "",
    ),
    (
        "cheb8",
        1,
        "ROOT::Math::Chebyshev8({V0},[0],[1],[2],[3],[4],[5],[6],[7],[8])",
        "",
    ),
    (
        "cheb9",
        1,
        "ROOT::Math::Chebyshev9({V0},[0],[1],[2],[3],[4],[5],[6],[7],[8],[9])",
        "",
    ),
    (
        "crystalball",
        1,
        "[0]*ROOT::Math::crystalball_function({V0},[3],[4],[2],[1])",
        "[0]*ROOT::Math::crystalball_pdf({V0},[3],[4],[2],[1])",
    ),
    ("expo", 1, "exp([0]+[1]*{V0})", ""),
    ("expo", 2, "exp([0]+[1]*{V0}+[2]*{V1})", ""),
    (
        "gaus",
        1,
        "[0]*exp(-0.5*(({V0}-[1])/[2])*(({V0}-[1])/[2]))",
        "[0]*exp(-0.5*(({V0}-[1])/[2])*(({V0}-[1])/[2]))/(sqrt(2*pi)*[2])",
    ),
    (
        "gaus",
        2,
        "[0]*exp(-0.5*(({V0}-[1])/[2])^2 - 0.5*(({V1}-[3])/[4])^2)",
        "",
    ),
    (
        "gaus",
        3,
        "[0]*exp(-0.5*(({V0}-[1])/[2])^2 - 0.5*(({V1}-[3])/[4])^2 - 0.5*(({V2}-[5])/[6])^2)",
        "",
    ),
    (
        "landau",
        1,
        "[0]*TMath::Landau({V0},[1],[2],false)",
        "[0]*TMath::Landau({V0},[1],[2],true)",
    ),
    (
        "landau",
        2,
        "[0]*TMath::Landau({V0},[1],[2],false)*TMath::Landau({V1},[3],[4],false)",
        "TMath::Landau({V0},[0],[1],true)*TMath::Landau({V1},[2],[3],true)",
    ),
];

/// The names ROOT rewrites to a parametrized function with its variables,
/// wherever they are, in its order.
const OLD_NAMES: [(&str, &str); 12] = [
    ("xyzgaus", "gaus[x,y,z]"),
    ("xygausn", "gausn[x,y]"),
    ("xygaus", "gaus[x,y]"),
    ("xgaus", "gaus[x]"),
    ("ygaus", "gaus[y]"),
    ("zgaus", "gaus[z]"),
    ("xyexpo", "expo[x,y]"),
    ("xexpo", "expo[x]"),
    ("yexpo", "expo[y]"),
    ("zexpo", "expo[z]"),
    ("xylandaun", "landaun[x,y]"),
    ("xylandau", "landau[x,y]"),
];

/// `fNumber` of a parametrized function alone (`functionsNumbers`).
fn function_number(name: &str) -> i32 {
    match name {
        "gaus" => 100,
        "bigaus" => 102,
        "expo" => 200,
        "landau" => 400,
        "crystalball" => 500,
        _ => 0,
    }
}

/// Whether the occurrence of a name at `pos`, `len` long, stands alone:
/// nothing of a name before it, and after it the end, an operator or a
/// parenthesis.
fn alone(f: &Text, pos: isize, len: isize) -> bool {
    let next = f.at(pos + len);
    (pos == 0 || !is_name_char(f.at(pos - 1)))
        && (pos + len >= f.len() || is_operator(next) || matches!(next, b'(' | b')'))
}

/// Whether `polN` at `pos` has its variable before it (`xpol2`), which
/// must be x; refused if ROOT would read another name there.
fn pol_variable(f: &Text, pol: isize, token: &str) -> Result<bool, String> {
    let before = f.at(pol - 1);
    if pol == 0 || !is_name_char(before) || before == b':' {
        if pol >= 2 && before == b':' && f.at(pol - 2) == b':' {
            return Err(cannot_expand(token, "pol"));
        }
        return Ok(false);
    }
    let mut start = pol - 1;
    while start >= 0 && is_name_char(f.at(start)) && f.at(start) != b':' {
        start -= 1;
    }
    match f.sub(start + 1, pol - start - 1).as_slice() {
        b"x" => Ok(true),
        b"y" | b"z" | b"t" => Err(not_x(token)),
        _ => Err(cannot_expand(token, "pol")),
    }
}

/// What `HandlePolN` writes for `polN(counter)`: `[c]+[c+1]*x+[c+2]*x^2…`,
/// in parentheses past degree 0.
fn polynomial(counter: i32, degree: i32) -> String {
    let mut replacement = format!("[{counter}]");
    for i in 1..=degree {
        let p = i64::from(counter) + i64::from(i);
        // Writing to a `String` does not fail.
        let _ = if i == 1 {
            write!(replacement, "+[{p}]*x")
        } else {
            write!(replacement, "+[{p}]*x^{i}")
        };
    }
    if degree > 0 {
        replacement = format!("({replacement})");
    }
    replacement
}

/// ROOT replaces the pattern of a `polN` wherever it is: it must be the
/// shortcut each time (not `pol1` of `pol10` or `xpol1`).
fn pol_everywhere(f: &Text, pattern: &[u8], token: &str) -> Result<(), String> {
    let len = isize::try_from(pattern.len()).unwrap_or(isize::MAX);
    let mut at = f.index(pattern, 0);
    if at == NPOS {
        return Err(cannot_expand(token, "pol"));
    }
    while at != NPOS {
        let next = f.at(at + len);
        // (`@`, linear parts, is not a name to rhizoid.)
        let prev = f.at(at - 1);
        let whole = (at == 0 || !is_name_char(prev) || matches!(prev, b':' | b'@'))
            && (at + len >= f.len() || !is_name_char(next) || next == b'@')
            && (next != b'(' || pattern.ends_with(b")"));
        if !whole {
            return Err(cannot_expand(&f.token(at), "pol"));
        }
        at = f.index(pattern, at + 1);
    }
    Ok(())
}

/// The old names of shortcuts with their variable (`xgaus`, `xylandau`),
/// written as ROOT writes them now (`gaus[x]`): only as whole names, as
/// ROOT also replaces them inside other names.
fn old_names(f: &mut Text) -> Result<(), String> {
    for (old, new) in OLD_NAMES {
        let o = old.as_bytes();
        let len = isize::try_from(o.len()).unwrap_or(isize::MAX);
        let mut at = f.index(o, 0);
        while at != NPOS {
            if !alone(f, at, len) {
                let shortcut = new.split('[').next().unwrap_or(new);
                return Err(cannot_expand(&f.token(at), shortcut));
            }
            at = f.index(o, at + 1);
        }
        f.replace_all(o, new.as_bytes());
    }
    Ok(())
}

/// The variables of a shortcut.
struct Variables {
    /// Each variable.
    names: Vec<Vec<u8>>,
    /// Where the bracket closes, or [`NPOS`] without one.
    closing: isize,
    /// What the brackets hold, as written.
    written: Vec<u8>,
}

/// The variables of a shortcut at `open_bracket`: in brackets
/// (`gaus[x]`), or x, y, z up to its dimension.
fn shortcut_variables(
    f: &Text,
    open_bracket: isize,
    dim: i32,
    token: &str,
    name: &str,
) -> Result<Variables, String> {
    if open_bracket >= f.len() || f.at(open_bracket) != b'[' {
        let variables = [b"x", b"y", b"z"]
            .iter()
            .take(usize::try_from(dim).unwrap_or(0))
            .map(|v| v.to_vec())
            .collect();
        return Ok(Variables {
            names: variables,
            closing: NPOS,
            written: Vec::new(),
        });
    }
    let closing = f.find(b']', open_bracket);
    if closing == NPOS {
        return Err(cannot_expand(token, name));
    }
    let var_list = f.sub(open_bracket + 1, closing - open_bracket - 1);
    let variables: Vec<Vec<u8>> = var_list
        .split(|&b| b == b',')
        .map(|v| v.iter().copied().filter(|&b| is_name_char(b)).collect())
        .collect();
    // ROOT pastes the variables into the body, which may paste a shortcut
    // again (`gaus[gaus[x]]`) without end: only the variables themselves
    // are taken.
    if variables
        .iter()
        .any(|v| !matches!(v.as_slice(), b"x" | b"y" | b"z"))
    {
        return Err(cannot_expand(token, name));
    }
    Ok(Variables {
        names: variables,
        closing,
        written: var_list,
    })
}

/// The number of a shortcut's first parameter, in parentheses at
/// `open_paren` (`gaus(3)`); `None` without.
fn shortcut_counter(
    f: &Text,
    open_paren: isize,
    token: &str,
    name: &str,
) -> Result<Option<i32>, String> {
    if f.at(open_paren) != b'(' || open_paren >= f.len() {
        return Ok(None);
    }
    let digits = f.find(b')', open_paren);
    let raw = f.sub(open_paren + 1, digits - open_paren - 1);
    let canonical = raw.first() != Some(&b'0') || raw.len() == 1;
    if digits == NPOS || raw.is_empty() || !raw.iter().all(u8::is_ascii_digit) || !canonical {
        return Err(cannot_expand(token, name));
    }
    atoi(&raw).map(Some)
}

impl Steps {
    /// `TFormula::HandlePolN`, for its old form `[x]polN[(M)]`.
    fn pol_n(&mut self, f: &mut Text, count: usize) -> Result<(), String> {
        // Each turn replaces at least one `pol`.
        let mut turns = f.len();
        let mut pol = f.index(b"pol", 0);
        while pol != NPOS && !f.is_a_parameter_name(pol) {
            turns -= 1;
            if turns < 0 {
                return Err(cannot_expand(&f.token(pol), "pol"));
            }
            let token = f.token(pol);
            let open = f.find(b'(', pol);
            let mut default_counter = open == NPOS;
            let mut sdegree = Vec::new();
            if !default_counter {
                let close = f.find(b')', pol);
                // The new form, `pol2(x, 0)` (or a call with commas after a
                // `pol` before it, which ROOT reads as one).
                let inside = f.sub(open + 1, close - open - 1);
                if inside.contains(&b',') {
                    return Err(cannot_expand(&token, "pol"));
                }
                sdegree = f.sub(pol + 3, open - pol - 3);
                if sdegree.is_empty() || !sdegree.iter().all(u8::is_ascii_digit) {
                    default_counter = true;
                }
            }
            let (degree, counter, default_degree) = if default_counter {
                let mut end = pol + 3;
                while end < f.len() && f.at(end).is_ascii_digit() {
                    end += 1;
                }
                let digits = f.sub(pol + 3, end - pol - 3);
                (atoi(&digits)?, 0, end == pol + 3)
            } else {
                let close = f.find(b')', pol);
                (
                    atoi(&sdegree)?,
                    atoi(&f.sub(open + 1, close - open))?,
                    false,
                )
            };
            let variable = pol_variable(f, pol, &token)?;
            if counter < 0 {
                return Err(cannot_expand(&token, "pol"));
            }
            let made = i64::from(counter) + i64::from(degree) + 1;
            if usize::try_from(made).ok().is_none_or(|made| made > count) {
                return Err(too_many(&token, made, count));
            }
            let var = if variable { "x" } else { "" };
            let replacement = polynomial(counter, degree);
            let pattern = if !default_counter {
                format!("{var}pol{degree}({counter})")
            } else if default_degree {
                format!("{var}pol")
            } else {
                format!("{var}pol{degree}")
            };
            let p = pattern.as_bytes();
            pol_everywhere(f, p, &token)?;
            if f.0 == p {
                self.linear = true;
                self.number = 300 + degree;
            }
            f.replace_all(p, replacement.as_bytes());
            pol = f.index(b"pol", 0);
        }
        Ok(())
    }

    /// `TFormula::HandleParametrizedFunctions`: `gaus`, `expo`, `landau`,
    /// `crystalball`, `breitwigner`, `chebN`, normalized with `n`, with
    /// their variables in brackets (`gaus[x]`) and the number of their
    /// first parameter in parentheses (`gaus(3)`).
    fn parametrized(&mut self, f: &mut Text, count: usize) -> Result<(), String> {
        old_names(f)?;
        // Each turn passes a name or expands one; an expansion may bring a
        // name to pass (`crystalball_function`), and the search starts
        // again. With n names (4 bytes or more each) and 21 shortcuts: at
        // most 2·n² + 21·n turns.
        let names = f.len() / 4 + 11;
        let mut turns = names.saturating_mul(names).saturating_mul(2);
        for (name, dim, body, normalized_body) in PARAMETRIZED {
            let n = name.as_bytes();
            let name_len = isize::try_from(n.len()).unwrap_or(isize::MAX);
            let mut pos = f.index(n, 0);
            while pos != NPOS && !f.is_a_parameter_name(pos) {
                turns -= 1;
                if turns < 0 {
                    return Err(cannot_expand(&f.token(pos), name));
                }
                let mut last = pos + name_len;
                // Part of a longer name: not the shortcut.
                if pos >= 1 && is_name_char(f.at(pos - 1)) {
                    pos = f.index(n, last);
                    continue;
                }
                let mut normalized = false;
                if last < f.len() {
                    normalized = f.at(last) == b'n';
                    if normalized {
                        last += 1;
                    }
                    let c = f.at(last);
                    if last < f.len()
                        && (c.is_ascii_alphanumeric()
                            || (!is_operator(c) && !matches!(c, b'(' | b')' | b'[' | b']')))
                    {
                        pos = f.index(n, last);
                        continue;
                    }
                }
                let token = f.token(pos);
                if normalized {
                    self.normalized = true;
                }
                // The variables, in brackets, or x (y, z).
                let open_bracket = pos + name_len + isize::from(normalized);
                let Variables {
                    names: variables,
                    closing,
                    written: var_list,
                } = shortcut_variables(f, open_bracket, dim, &token, name)?;
                let found_dim = i32::try_from(variables.len()).unwrap_or(i32::MAX);
                if found_dim != dim {
                    if PARAMETRIZED
                        .iter()
                        .any(|(other, d, ..)| *other == name && *d == found_dim)
                    {
                        pos = f.index(n, last);
                        continue;
                    }
                    return Err(cannot_expand(&token, name));
                }
                // The number of the first parameter, in parentheses.
                let open_paren = if closing == NPOS {
                    open_bracket
                } else {
                    closing + 1
                };
                let given = shortcut_counter(f, open_paren, &token, name)?;
                let default_counter = given.is_none();
                let counter = given.unwrap_or(0);
                let body = if normalized { normalized_body } else { body };
                if normalized && body.is_empty() {
                    return Err(format!(
                        "uses `{token}`: ROOT's shortcut `{name}` has no normalized form \
                         (`{name}n`): write `{name}`"
                    ));
                }
                if normalized && name == "breitwigner" {
                    return Err(format!(
                        "uses `{token}`, which ROOT 6.42 expands to a call `ROOT::Math::breitwigner_pdf` \
                         does not take: write `breitwigner`, or the function out"
                    ));
                }
                let replacement = substitute(body, &variables, counter, &token, count)?;
                let mut pattern = name.as_bytes().to_vec();
                if normalized {
                    pattern.push(b'n');
                }
                if closing != NPOS {
                    pattern.push(b'[');
                    pattern.extend_from_slice(&var_list);
                    pattern.push(b']');
                }
                if !default_counter {
                    pattern.extend_from_slice(format!("({counter})").as_bytes());
                }
                let pattern_len = isize::try_from(pattern.len()).unwrap_or(isize::MAX);
                if self.number == 0 && f.len() <= (pattern_len - pos) + 1 {
                    self.number = function_number(name) + 10 * (dim - 1);
                }
                f.replace(pos, pattern.len(), replacement.as_bytes());
                pos = f.index(n, 0);
            }
        }
        Ok(())
    }

    /// `TFormula::HandleLinear`: parts joined by `++` (`@` by now), each
    /// multiplied by a parameter of its own. The parts are returned.
    fn linear(&mut self, f: &mut Text) -> Result<Vec<String>, String> {
        if !f.contains(b"@") {
            return Ok(Vec::new());
        }
        let text = String::from_utf8(f.0.clone())
            .map_err(|_| "is not valid UTF-8 once ROOT rewrites it".to_owned())?;
        let parts: Vec<String> = text.split('@').map(str::to_owned).collect();
        if parts.iter().any(|part| balanced(part).is_err()) {
            return Err(
                "has linear parts (`++`) inside brackets: ROOT splits the whole expression at \
                 each `++`, so that one part opens what another closes, and crashes on it: \
                 write `++` only between whole parts, as `x++(x+1)`"
                    .into(),
            );
        }
        let mut has_parameters = false;
        for part in &parts {
            has_parameters |= match scan(part, 0) {
                Ok(scanned) => !scanned.names.is_empty(),
                Err(e) if e.starts_with("has a parameter `[") => true,
                Err(e) => return Err(e),
            };
        }
        if has_parameters {
            return Err(
                "has linear parts (`++`) and parameters, in brackets or from a shortcut: ROOT \
                 multiplies each part by a parameter of its own, numbered from 0, so the parts \
                 cannot have their own: write the parts without parameters"
                    .into(),
            );
        }
        let expanded: Vec<String> = parts
            .iter()
            .enumerate()
            .map(|(i, part)| format!("([{i}]*({part}))"))
            .collect();
        f.0 = expanded.join("+").into_bytes();
        self.linear = true;
        Ok(parts)
    }
}

/// A body of `PARAMETRIZED` with its variables and parameters numbered
/// from `counter`.
fn substitute(
    body: &str,
    variables: &[Vec<u8>],
    counter: i32,
    token: &str,
    count: usize,
) -> Result<String, String> {
    // The parameters it makes: up to its last, numbered from `counter`.
    let last = body
        .split('[')
        .skip(1)
        .filter_map(|p| p.split(']').next()?.parse::<i64>().ok())
        .max()
        .unwrap_or(0);
    let made = last + i64::from(counter) + 1;
    if usize::try_from(made).ok().is_none_or(|made| made > count) {
        return Err(too_many(token, made, count));
    }
    let mut out = String::with_capacity(body.len());
    let mut rest = body;
    while let Some(i) = rest.find(['{', '[']) {
        out.push_str(rest.get(..i).unwrap_or_default());
        let after = rest.get(i + 1..).unwrap_or_default();
        let (close, is_variable) = if rest.get(i..).is_some_and(|r| r.starts_with('{')) {
            (after.find('}'), true)
        } else {
            (after.find(']'), false)
        };
        let close = close.ok_or_else(|| cannot_expand(token, token))?;
        let inner = after.get(..close).unwrap_or_default();
        if is_variable {
            let n: usize = inner.trim_start_matches('V').parse().unwrap_or(usize::MAX);
            let variable = variables
                .get(n)
                .ok_or_else(|| cannot_expand(token, token))?;
            out.push_str(&String::from_utf8_lossy(variable));
        } else {
            let n = i64::from(inner.parse::<i32>().unwrap_or(0)) + i64::from(counter);
            // Writing to a `String` does not fail.
            let _ = write!(out, "[{n}]");
        }
        rest = after.get(close + 1..).unwrap_or_default();
    }
    out.push_str(rest);
    Ok(out)
}

/// `TFormula::IsOperator`.
fn is_operator(b: u8) -> bool {
    b"+^-/*<>|&!=?%".contains(&b)
}

/// `TFormula::IsBracket` (square brackets are not).
fn is_bracket(b: u8) -> bool {
    b"(){}".contains(&b)
}

/// `TFormula::IsFunctionNameChar`: square brackets are in names (`x[0]`),
/// and `:`, which ends a name unless it is `::` (`TMath::Exp`, but
/// `c?x:[0]`).
fn is_name_char(b: u8) -> bool {
    !is_bracket(b) && !is_operator(b) && b != b',' && b != b' '
}

/// `TFormula::HandleExponentiation`: `a^b` is `pow(a,b)`, and `a^2` is
/// `TMath::Sq(a)`, from the last `^` to the first.
fn exponentiation(f: &mut Text) -> Result<(), String> {
    // Each turn takes one `^` out.
    let mut turns =
        f.0.iter()
            .filter(|&&b| b == b'^')
            .fold(0_usize, |n, _| n + 1);
    let mut caret = f.last(b'^');
    while caret != NPOS && !f.is_a_parameter_name(caret) {
        if turns == 0 {
            break;
        }
        turns -= 1;
        // `operators` has refused a `^` at either end, and no expansion
        // puts one there.
        if caret == 0 {
            break;
        }
        // What is raised: back to an operator or a bracket, over `(…)`.
        let mut temp = caret - 1;
        if f.at(temp) == b')' {
            let mut depth = 1;
            temp -= 1;
            while depth != 0 && temp > 0 {
                if f.at(temp) == b')' {
                    depth += 1;
                }
                if f.at(temp) == b'(' {
                    depth -= 1;
                }
                temp -= 1;
            }
            temp += isize::from(depth == 0);
        }
        loop {
            temp -= 1;
            if temp >= 2 && f.is_scientific(temp - 1) {
                temp -= 3;
            }
            if !(temp >= 0 && !is_operator(f.at(temp)) && !is_bracket(f.at(temp))) {
                break;
            }
        }
        let left_pos = temp + 1;
        let left = f.sub(left_pos, caret - left_pos);
        // The power: to an operator, over `(…)`.
        temp = caret + 1;
        if temp >= f.len() {
            break;
        }
        let end = if f.at(temp) == b'(' {
            let mut depth = 1;
            temp += 1;
            while depth != 0 && temp < f.len() {
                if f.at(temp) == b')' {
                    depth -= 1;
                }
                if f.at(temp) == b'(' {
                    depth += 1;
                }
                temp += 1;
            }
            temp - 1
        } else {
            temp += isize::from(matches!(f.at(temp), b'-' | b'+'));
            let mut depth = 0;
            while temp < f.len() && (depth > 0 || !is_operator(f.at(temp))) {
                temp += 1;
                if f.is_scientific(temp) {
                    temp += 2;
                }
                if temp < f.len() && f.at(temp) == b'(' {
                    depth += 1;
                }
                if temp < f.len() && f.at(temp) == b')' {
                    if depth > 0 {
                        depth -= 1;
                    } else {
                        break;
                    }
                }
            }
            temp
        };
        let right = f.sub(caret + 1, (end - 1) - caret);
        let pattern_len = left.len() + 1 + right.len();
        let (l, r) = (
            String::from_utf8_lossy(&left),
            String::from_utf8_lossy(&right),
        );
        let replacement = if right == b"2" {
            format!("TMath::Sq({l})")
        } else {
            format!("pow({l},{r})")
        };
        beside_separator(&left, &right, &replacement)?;
        f.replace(left_pos, pattern_len, replacement.as_bytes());
        caret = f.last(b'^');
    }
    Ok(())
}

/// Refuses a power beside a comma or the `:` of `?:`, which ROOT takes
/// into the power: `left` and `right` are what ROOT raises and the power,
/// and `replacement` what it makes of them.
fn beside_separator(left: &[u8], right: &[u8], replacement: &str) -> Result<(), String> {
    let (l, r) = (
        String::from_utf8_lossy(left),
        String::from_utf8_lossy(right),
    );
    let (left_cut, right_cut) = (
        separators(left).last().copied(),
        separators(right).first().copied(),
    );
    if left_cut.is_some() || right_cut.is_some() {
        let base = left_cut.map_or(left, |i| left.get(i + 1..).unwrap_or_default());
        let power = right_cut.map_or(right, |i| right.get(..i).unwrap_or_default());
        let cut = left_cut
            .and_then(|i| left.get(i))
            .or_else(|| right_cut.and_then(|i| right.get(i)));
        let beside = if cut == Some(&b',') {
            "a comma"
        } else {
            "the `:` of `?:`"
        };
        return Err(format!(
            "has a power beside {beside}, `{l}^{r}`, which ROOT 6.42 reads as one power, \
                 `{replacement}`, as {beside} does not end what it raises: put the power in \
                 parentheses, as `({}^{})`",
            String::from_utf8_lossy(base),
            String::from_utf8_lossy(power)
        ));
    }
    Ok(())
}

/// Where `s` has a comma or the `:` of `?:` outside parentheses, brackets
/// and strings: what ROOT takes into a power that does not stop there.
fn separators(s: &[u8]) -> Vec<usize> {
    let mut found = Vec::new();
    let mut depth: usize = 0;
    let mut i = 0;
    while let Some(&c) = s.get(i) {
        match c {
            // Not braces: ROOT stores the formula without them.
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            b'[' | b'"' => {
                let close = if c == b'[' { b']' } else { b'"' };
                i += s
                    .get(i + 1..)
                    .and_then(|r| r.iter().position(|&b| b == close))
                    .map_or(s.len(), |n| n + 1);
            }
            b',' if depth == 0 => found.push(i),
            b':' if depth == 0
                && s.get(i + 1) != Some(&b':')
                && i.checked_sub(1).and_then(|p| s.get(p)) != Some(&b':') =>
            {
                found.push(i);
            }
            _ => {}
        }
        i += 1;
    }
    found
}

/// Refuses a shortcut ROOT leaves as it is: `chebN` past 10, one next
/// to `++` (a name to ROOT, with the `@` it makes of `++`), one after a
/// parameter whose name has the shortcut's (`[gaus]`), where ROOT stops
/// expanding it; and `CONV` or `NSUM` inside an expression.
fn left_unexpanded(f: &Text) -> Result<(), String> {
    let unexpanded = |pos: isize| {
        format!(
            "uses `{}`, which ROOT reads as its shortcut but leaves unexpanded: ROOT expands \
             `cheb0` to `cheb10` only, no shortcut next to `++`, and none after a \
             parameter whose name has one in it (as `[pole]` or `[gaus]`); write the function \
             out, or rename the parameter",
            f.token(pos)
        )
    };
    let mut pol = f.index(b"pol", 0);
    while pol != NPOS {
        if !f.is_a_parameter_name(pol) {
            return Err(unexpanded(pol));
        }
        pol = f.index(b"pol", pol + 1);
    }
    for name in [
        "bigaus",
        "breitwigner",
        "cheb",
        "crystalball",
        "expo",
        "gaus",
        "landau",
    ] {
        let n = name.as_bytes();
        let len = isize::try_from(n.len()).unwrap_or(isize::MAX);
        let mut pos = f.index(n, 0);
        while pos != NPOS {
            let mut last = pos + len;
            if name == "cheb" {
                while f.at(last).is_ascii_digit() {
                    last += 1;
                }
            }
            if f.at(last) == b'n' {
                last += 1;
            }
            let c = f.at(last);
            let expanded = !f.is_a_parameter_name(pos)
                && (pos == 0 || !is_name_char(f.at(pos - 1)))
                && (last >= f.len()
                    || !(c.is_ascii_alphanumeric()
                        || (!is_operator(c) && !matches!(c, b'(' | b')' | b'[' | b']'))));
            if expanded {
                return Err(unexpanded(pos));
            }
            pos = f.index(n, pos + 1);
        }
    }
    for name in ["CONV", "NSUM"] {
        let len = isize::try_from(name.len()).unwrap_or(isize::MAX);
        let mut pos = f.index(name.as_bytes(), 0);
        while pos != NPOS {
            if !f.is_a_parameter_name(pos)
                && (pos == 0 || !is_name_char(f.at(pos - 1)))
                && !is_name_char(f.at(pos + len))
            {
                return Err(if name == "CONV" {
                    "uses `CONV` inside an expression: ROOT reads `CONV(f,g)` only as the whole \
                     expression: make it the whole expression, or write the convolution out"
                        .to_owned()
                } else {
                    "uses `NSUM`, which rhizoid does not build (ROOT stores the integral of each \
                     term): write the sum out, each term divided by its integral"
                        .to_owned()
                });
            }
            pos = f.index(name.as_bytes(), pos + 1);
        }
    }
    Ok(())
}

/// What ROOT finds in an expression when it reads it.
#[derive(Debug, PartialEq)]
struct Scanned {
    /// The expression with numbered parameters named `[pN]`.
    formula: String,
    /// The parameter names, in ROOT's order.
    names: Vec<String>,
    uses_x: bool,
}

/// A parameter in ROOT's order (`TFormulaParamOrder`): numbered ones
/// (`p2`, `2`) by number first, then the others by their bytes.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Param {
    Numbered(u32),
    Named(String),
}

impl Param {
    fn name(&self) -> String {
        match self {
            Self::Numbered(n) => format!("p{n}"),
            Self::Named(s) => s.clone(),
        }
    }
}

/// The parameters of an expression ROOT has rewritten and whether it uses
/// x, found as `TFormula::ExtractFunctors` finds them. `count` is the
/// number of values given, which bounds numbered parameters: `[N]` makes
/// `N + 1`.
fn scan(s: &str, count: usize) -> Result<Scanned, String> {
    let b = s.as_bytes();
    // From an ASCII byte on: a whole string.
    let from = |i: usize| -> String { s.get(i..).unwrap_or_default().chars().take(24).collect() };
    let mut params = BTreeSet::new();
    let mut formula = String::with_capacity(s.len());
    let mut uses_x = false;
    let mut up_to: Option<u32> = None;
    // Where the expression is copied up to.
    let mut copied = 0;
    let mut i = 0;
    while let Some(&c) = b.get(i) {
        let prev = i.checked_sub(1).and_then(|p| b.get(p)).copied();
        let next = b.get(i + 1).copied();
        if c == b'[' {
            let Some(len) = b
                .get(i + 1..)
                .and_then(|r| r.iter().position(|&c| c == b']'))
            else {
                return Err(format!("has a `[` not closed by `]`: `{}`", from(i)));
            };
            let end = i + 1 + len;
            let raw = s.get(i + 1..end).unwrap_or_default();
            let found = parameter(raw, count)?;
            if let Param::Numbered(n) = found
                && raw.bytes().all(|b| b.is_ascii_digit())
            {
                // `[N]` makes `p0` to `pN`: added once, at the end.
                up_to = up_to.max(Some(n));
                // Named, as ROOT stores it.
                formula.push_str(s.get(copied..i).unwrap_or_default());
                formula.push_str("[p");
                formula.push_str(&n.to_string());
                formula.push(']');
                copied = end + 1;
            } else {
                params.insert(found);
            }
            i = end + 1;
        } else if c == b'"' {
            let Some(len) = b
                .get(i + 1..)
                .and_then(|r| r.iter().position(|&c| c == b'"'))
            else {
                return Err(format!("has a `\"` not closed: `{}`", from(i)));
            };
            i += len + 2;
        } else if matches!(c, b'e' | b'E')
            && prev.is_some_and(|p| p.is_ascii_digit() || p == b'.')
            && next.is_some_and(|n| n.is_ascii_digit() || n == b'+' || n == b'-')
        {
            // The exponent of a number: `2e-3`.
            i += 1;
        } else if matches!(c, b'x' | b'X')
            && prev == Some(b'0')
            && next.is_some_and(|n| n.is_ascii_hexdigit())
        {
            // A hexadecimal number: `0x1F`.
            while b.get(i).is_some_and(|&c| !is_operator(c)) {
                i += 1;
            }
            i += 1;
        } else if c.is_ascii_alphabetic() {
            let start = i;
            while let Some(&c) = b.get(i).filter(|&&c| is_name_char(c)) {
                if c == b':' {
                    if b.get(i + 1) != Some(&b':') {
                        break;
                    }
                    i += 1;
                }
                i += 1;
            }
            let name = s.get(start..i).unwrap_or_default();
            uses_x |= is_x(name)?;
        } else {
            i += 1;
        }
    }
    formula.push_str(s.get(copied..).unwrap_or_default());
    params.extend(up_to.into_iter().flat_map(|n| (0..=n).map(Param::Numbered)));
    Ok(Scanned {
        formula,
        names: params.iter().map(Param::name).collect(),
        uses_x,
    })
}

/// Whether a name is x, or why the formula is refused: a variable other
/// than x.
fn is_x(name: &str) -> Result<bool, String> {
    let base = name.split('[').next().unwrap_or_default();
    if name == "x" || name == "x[0]" {
        return Ok(true);
    }
    if matches!(base, "x" | "y" | "z" | "t") {
        return Err(not_x(name));
    }
    Ok(false)
}

/// The parameter in brackets (`[N]` makes `p0` to `pN` too, as in ROOT),
/// or why the formula is refused.
fn parameter(raw: &str, count: usize) -> Result<Param, String> {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    // The number of `[N]` or `[pN]`.
    let number = |prefix: &str, n: &str| -> Result<u32, String> {
        if n.len() > 1 && n.starts_with('0') {
            let n = n.trim_start_matches('0');
            let n = if n.is_empty() { "0" } else { n };
            return Err(format!(
                "numbers a parameter `[{raw}]` with a leading zero: write `[{prefix}{n}]`"
            ));
        }
        n.parse::<u32>()
            .ok()
            .filter(|&n| i32::try_from(n).is_ok())
            .ok_or_else(|| format!("numbers a parameter `[{raw}]` beyond ROOT's 2147483647"))
    };
    if raw.is_empty() {
        return Err(EMPTY_NAME.into());
    }
    if digits(raw) {
        let n = number("", raw)?;
        let made = usize::try_from(n).ok().and_then(|n| n.checked_add(1));
        if made.is_none_or(|made| made > count) {
            return Err(format!(
                "has a parameter `[{raw}]`, so at least {} parameters (`p0` to `p{n}`), got {}: \
                 give one value per parameter",
                u64::from(n) + 1,
                super::plural(count, "value")
            ));
        }
        return Ok(Param::Numbered(n));
    }
    if let Some(n) = raw.strip_prefix('p').filter(|n| digits(n)) {
        return Ok(Param::Numbered(number("p", n)?));
    }
    // `\s` is how a name has a space: spaces are taken out first. The
    // formula keeps `[a\sb]` as written, where ROOT 6.42 stores `[a b]`
    // and then cannot read its own file back (it counts a parameter `ab`
    // more): a difference kept on purpose.
    Ok(Param::Named(raw.replace("\\s", " ")))
}

/// `TFormula::SetPredefinedParamNames`: the parameters of a shortcut
/// alone, named (`gaus`: `Constant`, `Mean`, `Sigma`), in the names and in
/// the formula.
fn predefined_names(
    number: i32,
    mut formula: String,
    mut names: Vec<String>,
) -> Result<(String, Vec<String>), String> {
    let predefined: &[&str] = match number {
        100 => &["Constant", "Mean", "Sigma"],
        110 => &["Constant", "MeanX", "SigmaX", "MeanY", "SigmaY"],
        112 => &["Constant", "MeanX", "SigmaX", "MeanY", "SigmaY", "Rho"],
        120 => &[
            "Constant", "MeanX", "SigmaX", "MeanY", "SigmaY", "MeanZ", "SigmaZ",
        ],
        200 => &["Constant", "Slope"],
        400 => &["Constant", "MPV", "Sigma"],
        500 => &["Constant", "Mean", "Sigma", "Alpha", "N"],
        _ => &[],
    };
    for (i, new) in predefined.iter().enumerate() {
        let old = names.get(i).cloned().unwrap_or_default();
        let pattern = format!("[{old}]");
        if old.is_empty() || !formula.contains(&pattern) {
            return Err(format!(
                "is a shortcut alone whose first parameter is not `[0]`: ROOT names its \
                 parameters from `[0]` on (`{new}` is `[{i}]`), not where they are, and \
                 complains when it reads it; write the shortcut without a number, or with \
                 `(0)`"
            ));
        }
        formula = formula.replace(&pattern, &format!("[{new}]"));
        if let Some(name) = names.get_mut(i) {
            (*new).clone_into(name);
        }
    }
    Ok((formula, names))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(s: &str) -> Text {
        Text(s.as_bytes().to_vec())
    }

    /// The formula ROOT stores for an expression, with `count` values.
    fn stored(expression: &str, count: usize) -> String {
        parse(expression, count).expect(expression).text
    }

    #[test]
    fn the_exponent_of_a_number_is_told_from_an_operator() {
        assert!(text("1e-3").is_scientific(1));
        assert!(text("2E+3").is_scientific(1));
        assert!(text("1.e5").is_scientific(2));
        // Not an `e`, not after a digit or a point, not before a digit or
        // a sign.
        assert!(!text("12-3").is_scientific(1));
        assert!(!text("ae-3").is_scientific(1));
        assert!(!text("2e*3").is_scientific(1));
        assert!(!text("e-3").is_scientific(0));
        assert!(!text("2e").is_scientific(1));
    }

    #[test]
    fn a_parameter_name_is_inside_closed_brackets() {
        assert!(text("[gaus]").is_a_parameter_name(1));
        // A `[` after it, or one never closed, does not make it one.
        assert!(!text("x^[0]").is_a_parameter_name(1));
        assert!(!text("[a+x^2").is_a_parameter_name(4));
        assert!(!text("[a]+gaus").is_a_parameter_name(4));
    }

    #[test]
    fn numbers_are_read_with_their_sign() {
        assert_eq!(atoi(b"-12)"), Ok(-12));
        assert_eq!(atoi(b"+7"), Ok(7));
        assert_eq!(atoi(b"42x"), Ok(42));
        assert_eq!(atoi(b"x"), Ok(0));
    }

    #[test]
    fn an_old_name_stands_alone_between_operators_and_parentheses() {
        assert!(alone(&text("xgaus+1"), 0, 5));
        assert!(alone(&text("(xgaus)"), 1, 5));
        assert!(alone(&text("2*xgaus"), 2, 5));
        assert!(!alone(&text("axgaus"), 1, 5));
        assert!(!alone(&text("xgausa"), 0, 5));
        // Each one is checked, not the first only.
        assert_eq!(
            parse("xgaus+axgaus", 3),
            Err(cannot_expand("axgaus", "gaus"))
        );
    }

    #[test]
    fn the_variable_before_a_polynomial_is_x_alone() {
        assert_eq!(pol_variable(&text("xpol2"), 1, "xpol2"), Ok(true));
        assert_eq!(pol_variable(&text("x+pol1"), 2, "pol1"), Ok(false));
        assert_eq!(pol_variable(&text("a:pol1"), 2, "pol1"), Ok(false));
        assert_eq!(
            pol_variable(&text("abc::pol1"), 5, "pol1"),
            Err(cannot_expand("pol1", "pol"))
        );
        assert_eq!(
            pol_variable(&text("ypol1"), 1, "ypol1"),
            Err(not_x("ypol1"))
        );
    }

    #[test]
    fn powers_are_rewritten_as_root_rewrites_them() {
        // The power in parentheses, then more.
        assert_eq!(stored("x^(1+2)*x", 0), "pow(x,(1+2))*x");
        // What is raised: a number with its exponent, several bytes, or
        // in nested parentheses.
        assert_eq!(stored("1e-3^2", 0), "TMath::Sq(1e-3)");
        assert_eq!(stored("1.e-3^2", 0), "TMath::Sq(1.e-3)");
        assert_eq!(stored("x*x*x*x*1e-3^2", 0), "x*x*x*x*TMath::Sq(1e-3)");
        assert_eq!(stored("x*12^2", 0), "x*TMath::Sq(12)");
        assert_eq!(stored("2*((x+1)*x)^2", 0), "2*TMath::Sq(((x+1)*x))");
        // The power ends at an operator, also one after a number's digits.
        assert_eq!(stored("x^12-3", 0), "pow(x,12)-3");
        assert_eq!(stored("x^1e-3*x", 0), "pow(x,1e-3)*x");
        assert_eq!(stored("x*x^1e-3*x+1", 0), "x*pow(x,1e-3)*x+1");
        // But not at its sign, nor inside the parentheses it opens.
        assert_eq!(stored("x^-2*x", 0), "pow(x,-2)*x");
        assert_eq!(stored("x^((1+2)*x)*x", 0), "pow(x,((1+2)*x))*x");
        assert_eq!(stored("x^sin(exp(x)+1)*x", 0), "pow(x,sin(exp(x)+1))*x");
    }

    #[test]
    fn polynomials_are_found_where_root_finds_them() {
        assert_eq!(stored("pol*x", 1), "[p0]*x");
        // The sign after a `pol` without a degree is not its degree's.
        assert_eq!(stored("pol+1", 1), "[p0]+1");
        assert_eq!(stored("2*pol+1", 1), "2*[p0]+1");
        assert_eq!(parse("pol10", 11).map(|f| f.number), Ok(310));
        assert_eq!(stored("pol1(12)", 14), "([p12]+[p13]*x)");
        assert_eq!(stored("max(pol1(0),x)", 2), "max(([p0]+[p1]*x),x)");
        // A call with commas after a `pol`: ROOT reads them as one.
        assert_eq!(parse("pol1*f(x,0)", 2), Err(cannot_expand("pol1", "pol")));
        // A parenthesis never closed is refused before anything is read.
        assert_eq!(
            parse("pol1(12", 2),
            Err("has a `(` not closed by `)`: `(12`".into())
        );
    }

    #[test]
    fn shortcuts_are_numbered_by_name_and_dimension() {
        // ROOT 6.42 names the parameters of the gaussians of two and three
        // variables alone, and not those of `expo` and `landau`.
        let xy = ["Constant", "MeanX", "SigmaX", "MeanY", "SigmaY"];
        for (expression, count, number, names) in [
            ("gaus[x,x]", 5, 110, &xy[..]),
            ("bigaus[x,x]", 6, 112, &[&xy[..], &["Rho"]].concat()[..]),
            (
                "gaus[x,x,x]",
                7,
                120,
                &[&xy[..], &["MeanZ", "SigmaZ"]].concat()[..],
            ),
            ("expo[x,x]", 3, 210, &["p0", "p1", "p2"][..]),
            ("landau[x,x]", 5, 410, &["p0", "p1", "p2", "p3", "p4"][..]),
        ] {
            let formula = parse(expression, count).expect(expression);
            assert_eq!(formula.number, number, "{expression}");
            assert_eq!(formula.names, names, "{expression}");
        }
        assert_eq!(
            stored("bigaus[x,x]", 6),
            "[Constant]*ROOT::Math::bigaussian_pdf(x,x,[SigmaX],[SigmaY],[Rho],[MeanX],[MeanY])"
        );
        // A dimension the shortcut does not have.
        assert_eq!(
            parse("breitwigner[x,x]", 3),
            Err(cannot_expand("breitwigner[x", "breitwigner"))
        );
    }

    #[test]
    fn many_shortcuts_are_all_expanded() {
        // Each expansion passes the names the ones before it brought
        // (`bigaussian_pdf`): hundreds of turns, within the bound.
        let expression = vec!["bigaus[x,x](0)"; 28].join("+");
        let formula = parse(&expression, 6).expect("bigaus");
        assert_eq!(formula.text.matches("bigaussian_pdf").count(), 28);
    }

    #[test]
    fn a_comma_in_brackets_after_a_polynomial_is_a_call_with_commas() {
        // The first `(` and `)` after `pol1` are those inside the name in
        // brackets: what is between them has a comma, as in `f(x,0)`.
        assert_eq!(parse("pol1*[(a,)]", 3), Err(cannot_expand("pol1", "pol")));
    }

    #[test]
    fn a_normalized_shortcut_next_to_linear_parts_is_left_unexpanded() {
        // The byte after the `n` of `gausn` ends it, not the `n`.
        let e = parse("x++gausn", 5).expect_err("x++gausn");
        assert!(
            e.starts_with("uses `gausn`, which ROOT reads as its shortcut but leaves unexpanded"),
            "{e}"
        );
    }

    #[test]
    fn every_parameter_name_is_checked_after_one_of_several_bytes() {
        // The first name ends in a character of two bytes: the search goes
        // on past its `]`, to the second name.
        assert_eq!(
            check_brackets("[é]+[a^b]"),
            Err(
                "has a parameter name `[a^b]` with `^`, which ROOT rewrites: name it without"
                    .into()
            )
        );
    }

    #[test]
    fn the_scan_finds_x_where_root_finds_it() {
        let uses_x = |s: &str| scan(s, 0).expect(s).uses_x;
        // The exponent of a number, after a digit or a point, before a
        // digit: what follows it is read on its own.
        assert!(uses_x("1e5x"));
        assert!(uses_x("1.e5x"));
        // An `e` that is not one is a name's first byte.
        assert!(!uses_x("ex"));
        assert!(!uses_x("1ex"));
        // A string is skipped whole.
        assert!(!uses_x("\"a+x+\""));
        // A hexadecimal number runs to the next operator, as in ROOT, over
        // a comma.
        assert!(!uses_x("0x1,x"));
        // The operator that ends it is stepped over, not the byte before.
        assert!(!uses_x("0x1x+1"));
        // `::` is inside a name.
        assert!(!uses_x("a::x"));
    }

    #[test]
    fn the_scan_finds_each_parameter_after_another() {
        assert_eq!(
            scan("[a][b]", 0),
            Ok(Scanned {
                formula: "[a][b]".into(),
                names: vec!["a".into(), "b".into()],
                uses_x: false,
            })
        );
    }
}
