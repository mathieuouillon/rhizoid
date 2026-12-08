//! Functions as data: [`Function1`].

use std::collections::BTreeSet;

use crate::core::error::{Error, Result};
use crate::streamer::{DynObject, FromDyn, RootClass, ToDyn, Value};

/// The fewest and most points ROOT draws a function with (`TF1::SetNpx`).
const NPX: (i32, i32) = (4, 10_000_000);

/// A one-dimensional function (`TF1`), as stored: its formula, parameters
/// with their errors, limits and names, its domain, the number of points it
/// is drawn with, values saved from it, and the result of the fit that set
/// the parameters. A data model: **it does not evaluate the formula**.
///
/// Read from a file (on its own, or with [`Hist1::functions`](super::Hist1::functions)),
/// a function is written back with what the model does not expose (line
/// colours, a function defined in C++ code) unchanged.
///
/// Built with [`new`](Self::new), it is a formula, which ROOT parses and
/// compiles when it reads the function, as it does for its own. What only
/// evaluating the formula would give (values saved from it), the result of
/// a fit (errors of the parameters, χ², degrees of freedom) and the limits a
/// fit uses are written only if the caller sets them.
///
/// ```
/// use rhizoid_io::objects::Function1;
///
/// // Values in ROOT's order of the parameters: numbered ones by number,
/// // then named ones in alphabetical order (`offset`, then `slope`).
/// let mut line = Function1::new("line", "[slope]*x+[offset]", -1.0, 7.0, vec![-0.25, 1.5])?;
/// assert_eq!(line.par_names(), ["offset", "slope"]);
/// line.set_par_errors(vec![0.01, 0.1])?;
/// assert_eq!(line.formula(), "[slope]*x+[offset]");
/// # Ok::<(), rhizoid_io::Error>(())
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct Function1 {
    name: String,
    title: String,
    formula: String,
    parameters: Vec<f64>,
    par_errors: Vec<f64>,
    par_min: Vec<f64>,
    par_max: Vec<f64>,
    par_names: Vec<String>,
    domain: (f64, f64),
    npx: i32,
    saved: Vec<f64>,
    chisquare: f64,
    ndf: i32,
    source: Source,
}

/// Where a function comes from.
#[derive(Clone, Debug, PartialEq)]
enum Source {
    /// Read: the object, written back with the model's values in it.
    Read(Box<DynObject>),
    /// Built from a formula.
    Built {
        /// The expression as given: the title of the `TFormula`.
        expression: String,
        /// `TFormula::fNdim`: 1 if the formula uses x, 0 if it is a
        /// constant. ROOT checks it when it reads the function.
        ndim: i32,
    },
}

impl Function1 {
    /// A function of x by its formula, over `[xmin, xmax]`, with the values
    /// of its parameters: what `TF1(name, expression, xmin, xmax)` then
    /// `SetParameters` make. Its title is the expression, as ROOT's is.
    ///
    /// The expression is in ROOT's syntax (`[0]*x+[1]`,
    /// `[norm]*exp(-x/[tau])`, any C++ function cling knows). Parameters are
    /// in brackets: numbered, `[0]`, `[1]`, … (named `p0`, `p1`, …; `[2]`
    /// alone makes three, as in ROOT), or named, `[tau]`. `parameters` gives
    /// their values in ROOT's order, that of
    /// [`par_names`](Self::par_names): numbered ones by number, then named
    /// ones in alphabetical order.
    ///
    /// The values are needed here, not only after: `[N]` makes `N + 1`
    /// parameters, and the number of values bounds it.
    ///
    /// ROOT compiles the expression when it reads the function. rhizoid does
    /// not compile or evaluate it; it checks what it can without that. An
    /// expression that is not valid C++, or that calls a function ROOT does
    /// not know, is an error in ROOT, when ROOT reads it. A bare name in it
    /// can also be a function ROOT has read before, as for ROOT's own files.
    ///
    /// # Errors
    ///
    /// `InvalidInput`, saying why and what to write instead, if the
    /// expression is empty; if `parameters` does not give one value per
    /// parameter; if `xmin` is not below `xmax`, or either is not finite; if
    /// the expression uses a variable other than x (`y`, `z`, `t`, `x[1]`),
    /// a name ROOT replaces with a shortcut whose parameters it adds
    /// (`gaus`, `expo`, `landau`, `pol`, `cheb`, …, even inside a longer
    /// name: write them out), a range of parameters (`[0..2]`), linear parts
    /// (`++`), a lambda expression (`[](…)`), a parameter name with `**` or
    /// `--` (which ROOT rewrites), or a numbered parameter with a leading
    /// zero (`[01]`).
    pub fn new(
        name: impl Into<String>,
        expression: impl Into<String>,
        xmin: f64,
        xmax: f64,
        parameters: Vec<f64>,
    ) -> Result<Self> {
        let expression = expression.into();
        let scanned = scan(&expression, parameters.len())?;
        if scanned.names.len() != parameters.len() {
            let names = if scanned.names.is_empty() {
                String::new()
            } else {
                format!(" ({})", scanned.names.join(", "))
            };
            return Err(Error::invalid_input(format!(
                "the formula `{expression}` has {}{names}, got {}: give one value per \
                 parameter, in this order",
                plural(scanned.names.len(), "parameter"),
                plural(parameters.len(), "value"),
            )));
        }
        let name = name.into();
        check_domain(&format!("the function `{name}`"), xmin, xmax)?;
        let n = parameters.len();
        Ok(Self {
            name,
            title: expression.clone(),
            formula: scanned.formula,
            parameters,
            par_errors: vec![0.0; n],
            par_min: vec![0.0; n],
            par_max: vec![0.0; n],
            par_names: scanned.names,
            domain: (xmin, xmax),
            npx: 100,
            saved: Vec::new(),
            chisquare: 0.0,
            ndf: 0,
            source: Source::Built {
                expression,
                ndim: i32::from(scanned.uses_x),
            },
        })
    }

    /// The name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The title.
    pub fn title(&self) -> &str {
        &self.title
    }

    /// Sets the title.
    pub fn set_title(&mut self, title: impl Into<String>) {
        self.title = title.into();
    }

    /// The formula, as stored: without spaces, numbered parameters named
    /// (`[p0]*x+[p1]`). ROOT rewrites some of it further when it stores or
    /// reads it (`x^2` is `TMath::Sq(x)`). Empty for functions defined in
    /// C++ code.
    pub fn formula(&self) -> &str {
        &self.formula
    }

    /// The parameter values, in the order of [`par_names`](Self::par_names).
    pub fn parameters(&self) -> &[f64] {
        &self.parameters
    }

    /// Sets the parameter values, in the order of
    /// [`par_names`](Self::par_names).
    ///
    /// # Errors
    ///
    /// `InvalidInput` unless there is one value per parameter.
    pub fn set_parameters(&mut self, parameters: Vec<f64>) -> Result<()> {
        self.check_per_parameter("value", parameters.len())?;
        self.parameters = parameters;
        Ok(())
    }

    /// The parameter errors (0 where not set).
    pub fn par_errors(&self) -> &[f64] {
        &self.par_errors
    }

    /// Sets the parameter errors, in the order of
    /// [`par_names`](Self::par_names).
    ///
    /// # Errors
    ///
    /// `InvalidInput` unless there is one error per parameter.
    pub fn set_par_errors(&mut self, errors: Vec<f64>) -> Result<()> {
        self.check_per_parameter("error", errors.len())?;
        self.par_errors = errors;
        Ok(())
    }

    /// The lower and upper limits of the parameters in a fit (`fParMin`,
    /// `fParMax`): ROOT writes 0 and 0 for "no limits", and the value of a
    /// fixed parameter as both.
    pub fn par_limits(&self) -> (&[f64], &[f64]) {
        (&self.par_min, &self.par_max)
    }

    /// Sets the limits of the parameters in a fit, in the order of
    /// [`par_names`](Self::par_names).
    ///
    /// # Errors
    ///
    /// `InvalidInput` unless there is one lower and one upper limit per
    /// parameter.
    pub fn set_par_limits(&mut self, min: Vec<f64>, max: Vec<f64>) -> Result<()> {
        self.check_per_parameter("lower limit", min.len())?;
        self.check_per_parameter("upper limit", max.len())?;
        self.par_min = min;
        self.par_max = max;
        Ok(())
    }

    /// The parameter names, in the order of their values.
    pub fn par_names(&self) -> &[String] {
        &self.par_names
    }

    /// The domain `[xmin, xmax]`.
    pub fn domain(&self) -> (f64, f64) {
        self.domain
    }

    /// The number of points ROOT draws the function with (`fNpx`; 100
    /// unless set).
    pub fn npx(&self) -> i32 {
        self.npx
    }

    /// Sets the number of points ROOT draws the function with.
    ///
    /// # Errors
    ///
    /// `InvalidInput` unless it is from 4 to 10 000 000, the range
    /// `TF1::SetNpx` takes.
    pub fn set_npx(&mut self, npx: i32) -> Result<()> {
        let (lo, hi) = NPX;
        if !(lo..=hi).contains(&npx) {
            return Err(Error::invalid_input(format!(
                "{npx} points to draw the function `{}` with: give {lo} to {hi}, what \
                 `TF1::SetNpx` takes",
                self.name
            )));
        }
        self.npx = npx;
        Ok(())
    }

    /// The values saved from the function, as stored (`fSave`; empty if
    /// none): `n + 1` values at `xmin + i·(xmax − xmin)/n`, then `xmin` and
    /// `xmax`, as [`set_saved`](Self::set_saved) and `TF1::Save` write them
    /// (with a histogram's bins, `TF1::Save` ends them with `xmin`, `xmax`,
    /// `xmax`). Not the arguments of `set_saved`: those are the values
    /// without the range. ROOT draws and evaluates a function defined in C++
    /// code from them, and a formula from its formula.
    pub fn saved(&self) -> &[f64] {
        &self.saved
    }

    /// Saves values from the function: `values[i]` is its value at
    /// `xmin + i·(xmax − xmin)/(values.len() − 1)`, as `TF1::Save` saves
    /// them (`fNpx + 1` values). rhizoid does not compute them: they are the
    /// caller's.
    ///
    /// # Errors
    ///
    /// `InvalidInput` with fewer than two values, or unless `xmin` is below
    /// `xmax` and both are finite.
    pub fn set_saved(&mut self, values: Vec<f64>, xmin: f64, xmax: f64) -> Result<()> {
        if values.len() < 2 {
            return Err(Error::invalid_input(format!(
                "{} to save from the function `{}`: save at least two, at xmin and xmax",
                plural(values.len(), "value"),
                self.name
            )));
        }
        check_domain(
            &format!("the values saved from the function `{}`", self.name),
            xmin,
            xmax,
        )?;
        let mut saved = values;
        saved.extend([xmin, xmax]);
        self.saved = saved;
        Ok(())
    }

    /// The χ² of the fit that set the parameters (0 if none).
    pub fn chisquare(&self) -> f64 {
        self.chisquare
    }

    /// The degrees of freedom of that fit.
    pub fn ndf(&self) -> i32 {
        self.ndf
    }

    /// Sets the result of the fit that set the parameters: its χ² and its
    /// degrees of freedom.
    pub fn set_fit(&mut self, chisquare: f64, ndf: i32) {
        self.chisquare = chisquare;
        self.ndf = ndf;
    }

    fn check_per_parameter(&self, what: &str, got: usize) -> Result<()> {
        let n = self.parameters.len();
        if got == n {
            Ok(())
        } else {
            Err(Error::invalid_input(format!(
                "the function `{}` has {}, got {}: give one per parameter",
                self.name,
                plural(n, "parameter"),
                plural(got, what)
            )))
        }
    }
}

/// What `TF1(name, expression, xmin, xmax)` makes: the attributes ROOT's
/// constructor sets, the formula in a `TFormula`. The values of the model
/// are set after.
fn built(name: &str, formula: &str, expression: &str, ndim: i32, names: &[String]) -> DynObject {
    let params: Vec<Value> = names
        .iter()
        .zip(0_i32..)
        .map(|(name, index)| {
            DynObject::new("pair<TString,int>")
                .with("first", name.as_str())
                .with("second", index)
                .into()
        })
        .collect();
    let tformula = DynObject::new("TFormula")
        // `kNotGlobal`: the formula of a function is not in ROOT's list of
        // functions (the function is).
        .with("fBits", 0x0400_u32)
        .with("fName", name)
        .with("fTitle", expression)
        .with("fAllParametersSetted", true)
        .with("fParams", Value::List(params))
        .with("fFormula", formula)
        .with("fNdim", ndim)
        .with("fNumber", 0_i32)
        .with("fLinearParts", Value::List(Vec::new()))
        .with("fVectorized", false);
    DynObject::new(Function1::CLASS_NAME)
        .with("fBits", 0_u32)
        .with("fLineColor", 2_i16)
        .with("fLineStyle", 1_i16)
        .with("fLineWidth", 2_i16)
        .with("fFillColor", 19_i16)
        .with("fFillStyle", 0_i16)
        .with("fMarkerColor", 1_i16)
        .with("fMarkerStyle", 1_i16)
        .with("fMarkerSize", 1.0_f32)
        .with("fNpar", i32::try_from(names.len()).unwrap_or(i32::MAX))
        .with("fNdim", 1_i32)
        // `kFormula`.
        .with("fType", 0_i32)
        .with("fNpfits", 0_i32)
        .with("fMinimum", -1111.0)
        .with("fMaximum", -1111.0)
        .with("fNormalized", false)
        .with("fNormIntegral", 0.0)
        .with("fFormula", tformula)
        .with("fParams", Value::Null)
        .with("fComposition", Value::Null)
}

/// Refuses a domain that is not `xmin < xmax`, both finite.
fn check_domain(what: &str, xmin: f64, xmax: f64) -> Result<()> {
    if xmin.is_finite() && xmax.is_finite() && xmin < xmax {
        Ok(())
    } else {
        Err(Error::invalid_input(format!(
            "the domain [{xmin}, {xmax}] of {what}: give xmin below xmax, both finite"
        )))
    }
}

/// `1 value`, `2 values`.
fn plural(n: usize, what: &str) -> String {
    if n == 1 {
        format!("1 {what}")
    } else {
        format!("{n} {what}s")
    }
}

/// What ROOT finds in an expression when it reads it.
#[derive(Debug, PartialEq)]
struct Scanned {
    /// The expression as ROOT stores it, as far as rhizoid follows ROOT:
    /// without spaces, numbered parameters named `[pN]`.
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

/// The shortcut of ROOT's, bringing parameters of its own, that ROOT reads
/// in a name: `TFormula`'s parametrized functions and `polN`, which ROOT
/// replaces wherever their text is (`polar` too), `chebN`, and the
/// compositions `TF1` makes of `CONV` and `NSUM`.
fn shortcut(name: &str) -> Option<&'static str> {
    const ANYWHERE: [&str; 7] = [
        "gaus",
        "landau",
        "expo",
        "crystalball",
        "breitwigner",
        "pol",
        "cheb",
    ];
    ANYWHERE
        .into_iter()
        .find(|s| name.contains(s))
        .or_else(|| ["CONV", "NSUM"].into_iter().find(|s| name == *s))
}

/// `TFormula::IsOperator`.
fn is_operator(b: u8) -> bool {
    b"+^-/*<>|&!=?%".contains(&b)
}

/// `TFormula::IsFunctionNameChar`: square brackets are in names (`x[0]`),
/// and `:`, which ends a name unless it is `::` (`TMath::Exp`, but
/// `c?x:[0]`).
fn is_name_char(b: u8) -> bool {
    !b"(){}, ".contains(&b) && !is_operator(b)
}

/// The parameters of an expression and whether it uses x, found as
/// `TFormula::ExtractFunctors` finds them, after the steps of
/// `TFormula::PreProcessFormula` that change them. `count` is the number of
/// values given, which bounds numbered parameters: `[N]` makes `N + 1`.
fn scan(expression: &str, count: usize) -> Result<Scanned> {
    let refuse = |why: String| Error::invalid_input(format!("the formula `{expression}` {why}"));
    if expression.contains("++") {
        return Err(refuse(
            "has linear parts (`++`), which rhizoid does not write: write the sum with `+`".into(),
        ));
    }
    // ROOT takes the spaces out first.
    let s: String = expression.chars().filter(|&c| c != ' ').collect();
    if s.is_empty() {
        return Err(refuse(
            "is empty: a function needs an expression, such as `[0]*x+[1]`".into(),
        ));
    }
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
                return Err(refuse(format!(
                    "has a `[` not closed by `]`: `{}`",
                    from(i)
                )));
            };
            let end = i + 1 + len;
            let raw = s.get(i + 1..end).unwrap_or_default();
            let found = parameter(raw, count).map_err(refuse)?;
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
                return Err(refuse(format!("has a `\"` not closed: `{}`", from(i))));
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
            uses_x |= is_x(name).map_err(refuse)?;
        } else {
            i += 1;
        }
    }
    formula.push_str(s.get(copied..).unwrap_or_default());
    params.extend(up_to.into_iter().flat_map(|n| (0..=n).map(Param::Numbered)));
    // As ROOT stores it: `x + +1` is not linear parts.
    let formula = formula.replace("++", "+ +");
    Ok(Scanned {
        formula,
        names: params.iter().map(Param::name).collect(),
        uses_x,
    })
}

/// Whether a name is x, or why the formula is refused: a variable other
/// than x, or a name ROOT reads a shortcut in.
fn is_x(name: &str) -> core::result::Result<bool, String> {
    let base = name.split('[').next().unwrap_or_default();
    if name == "x" || name == "x[0]" {
        return Ok(true);
    }
    if matches!(base, "x" | "y" | "z" | "t") {
        return Err(format!(
            "uses `{name}`: a TF1 is a function of x alone (`x` or `x[0]`)"
        ));
    }
    if let Some(shortcut) = shortcut(base) {
        let named = if base == shortcut {
            format!("ROOT's shortcut `{base}`")
        } else {
            format!("`{base}`, where ROOT reads its shortcut `{shortcut}`")
        };
        return Err(format!(
            "uses {named}, whose parameters ROOT adds and rhizoid does not: write it out with \
             its parameters in brackets, as `TFormula::GetExpFormula` shows it (`gaus` is \
             `[Constant]*exp(-0.5*((x-[Mean])/[Sigma])*((x-[Mean])/[Sigma]))`)"
        ));
    }
    Ok(false)
}

/// The parameter in brackets (`[N]` makes `p0` to `pN` too, as in ROOT),
/// or why the formula is refused.
fn parameter(raw: &str, count: usize) -> core::result::Result<Param, String> {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    // The number of `[N]` or `[pN]`.
    let number = |prefix: &str, n: &str| -> core::result::Result<u32, String> {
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
        return Err(
            "has an empty parameter name `[]` (a lambda expression?): rhizoid writes formulas \
             only; name each parameter, as `[0]` or `[name]`"
                .into(),
        );
    }
    if let Some((lo, hi)) = raw.split_once("..")
        && digits(lo)
        && digits(hi)
    {
        return Err(format!(
            "has a range of parameters `[{raw}]`: write each parameter, `[{lo}]`, …, `[{hi}]`"
        ));
    }
    if digits(raw) {
        let n = number("", raw)?;
        let made = usize::try_from(n).ok().and_then(|n| n.checked_add(1));
        if made.is_none_or(|made| made > count) {
            return Err(format!(
                "has a parameter `[{raw}]`, so at least {} parameters (`p0` to `p{n}`), got {}: \
                 give one value per parameter",
                u64::from(n) + 1,
                plural(count, "value")
            ));
        }
        return Ok(Param::Numbered(n));
    }
    if let Some(n) = raw.strip_prefix('p').filter(|n| digits(n)) {
        return Ok(Param::Numbered(number("p", n)?));
    }
    // ROOT rewrites these where they are, in a name too.
    if let Some(op) = ["**", "--"].into_iter().find(|op| raw.contains(op)) {
        return Err(format!(
            "has a parameter name `[{raw}]` with `{op}`, which ROOT rewrites: name it without"
        ));
    }
    // `\s` is how a name has a space: spaces are taken out first.
    Ok(Param::Named(raw.replace("\\s", " ")))
}

impl RootClass for Function1 {
    const CLASS_NAME: &'static str = "TF1";
}

/// A `vector<double>` member as a vector (empty when absent).
fn floats(o: &DynObject, m: &str) -> Result<Vec<f64>> {
    match o.get(m) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(v) => Vec::<f64>::try_from(v),
    }
}

impl FromDyn for Function1 {
    fn from_dyn(obj: &DynObject) -> Result<Self> {
        super::expect_class(obj, Self::CLASS_NAME)?;
        let (mut formula, mut parameters, mut par_names) = (String::new(), Vec::new(), Vec::new());
        if let Some(Value::Object(f)) = obj.get("fFormula") {
            // A formula: its expression, values, and names by index.
            f.str("fFormula")
                .unwrap_or_default()
                .clone_into(&mut formula);
            parameters = floats(f, "fClingParameters")?;
            let mut names: Vec<(i64, String)> = f
                .get("fParams")
                .and_then(Value::as_list)
                .unwrap_or_default()
                .iter()
                .filter_map(|pair| {
                    let pair = pair.as_object()?;
                    let (name, index) = (pair.get("first")?, pair.get("second")?);
                    Some((index.as_i64()?, name.as_str()?.to_owned()))
                })
                .collect();
            names.sort_by_key(|(i, _)| *i);
            par_names = names.into_iter().map(|(_, n)| n).collect();
        } else if let Some(Value::Object(p)) = obj.get("fParams") {
            // A function in C++ code: its parameters only.
            parameters = floats(p, "fParameters")?;
            par_names = p
                .get("fParNames")
                .and_then(Value::as_list)
                .unwrap_or_default()
                .iter()
                .filter_map(|n| n.as_str().map(str::to_owned))
                .collect();
        }
        Ok(Self {
            name: obj.str("fName")?.to_owned(),
            title: obj.str("fTitle")?.to_owned(),
            formula,
            parameters,
            par_errors: floats(obj, "fParErrors")?,
            par_min: floats(obj, "fParMin")?,
            par_max: floats(obj, "fParMax")?,
            par_names,
            domain: (obj.f64("fXmin")?, obj.f64("fXmax")?),
            npx: i32::try_from(obj.member("fNpx")?)?,
            saved: floats(obj, "fSave")?,
            chisquare: obj.f64("fChisquare")?,
            ndf: i32::try_from(obj.member("fNDF")?)?,
            source: Source::Read(Box::new(obj.clone())),
        })
    }
}

impl ToDyn for Function1 {
    /// The function read, or built, with the model's values.
    fn to_dyn(&self) -> DynObject {
        let mut o = match &self.source {
            Source::Read(origin) => (**origin).clone(),
            Source::Built { expression, ndim } => built(
                &self.name,
                &self.formula,
                expression,
                *ndim,
                &self.par_names,
            ),
        };
        // The parameters are in the formula, or in those of a function in
        // C++ code.
        for (holder, member) in [("fFormula", "fClingParameters"), ("fParams", "fParameters")] {
            if let Some(Value::Object(h)) = o.get(holder) {
                let mut h = (**h).clone();
                h.set(member, self.parameters.clone());
                o.set(holder, h);
                break;
            }
        }
        o.set("fName", self.name.as_str())
            .set("fTitle", self.title.as_str())
            .set("fXmin", self.domain.0)
            .set("fXmax", self.domain.1)
            .set("fNpx", self.npx)
            .set("fNDF", self.ndf)
            .set("fChisquare", self.chisquare)
            .set("fParErrors", self.par_errors.clone())
            .set("fParMin", self.par_min.clone())
            .set("fParMax", self.par_max.clone())
            .set("fSave", self.saved.clone());
        // ROOT 5 counts the saved values in a member of their own.
        if o.get("fNsave").is_some() {
            o.set(
                "fNsave",
                i32::try_from(self.saved.len()).unwrap_or(i32::MAX),
            );
        }
        o
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refused(expression: &str, values: usize) -> String {
        let e = Function1::new("f", expression, 0.0, 1.0, vec![0.0; values]).expect_err(expression);
        assert_eq!(e.kind(), crate::ErrorKind::InvalidInput, "{e}");
        e.to_string()
    }

    fn names(expression: &str, values: usize) -> Vec<String> {
        Function1::new("f", expression, 0.0, 1.0, vec![0.0; values])
            .expect(expression)
            .par_names()
            .to_vec()
    }

    fn ndim(f: &Function1) -> i32 {
        match &f.source {
            Source::Built { ndim, .. } => *ndim,
            Source::Read(_) => -1,
        }
    }

    #[test]
    fn parameters_are_found_and_ordered_as_root_does() {
        assert_eq!(names("[0]*x+[1]", 2), ["p0", "p1"]);
        // `[2]` makes three, as in ROOT; `[p3]` only itself.
        assert_eq!(names("[0]+[2]*x", 3), ["p0", "p1", "p2"]);
        assert_eq!(names("[2]+[0]*x", 3), ["p0", "p1", "p2"]);
        assert_eq!(names("x*[p3]", 1), ["p3"]);
        assert_eq!(names("[p1]+[0]", 2), ["p0", "p1"]);
        assert_eq!(names("[p]*x", 1), ["p"]);
        assert_eq!(
            names("[10]+[9]", 11).last().map(String::as_str),
            Some("p10")
        );
        // Numbered first, then named by their bytes.
        assert_eq!(names("[b]+[a]+[1]", 4), ["p0", "p1", "a", "b"]);
        assert_eq!(names("[B]+[a]", 2), ["B", "a"]);
        assert_eq!(names("[a b]*x", 1), ["ab"]);
        assert_eq!(names("[my\\sname]*x", 1), ["my name"]);
        assert_eq!(names("[a..b]*x", 1), ["a..b"]);
        // Not parameters: a variable's index, numbers, strings.
        assert_eq!(names("x[0]*[1]", 2), ["p0", "p1"]);
        assert_eq!(names("1e-3*x+0x1F", 0), Vec::<String>::new());
        assert_eq!(names("x+\"[a]\"", 0), Vec::<String>::new());
        assert_eq!(names("\"a\"+[0]", 1), ["p0"]);
        assert_eq!(
            names("[0]*TMath::Gaus(x,[mu],[sigma])", 3),
            ["p0", "mu", "sigma"]
        );
        // A single `:` ends a name: the parameter and x after it count.
        assert_eq!(names("x>[0]?x:[1]*x", 2), ["p0", "p1"]);
        assert_eq!(
            ndim(&Function1::new("f", "[0]<1?x:2", 0.0, 1.0, vec![0.0]).expect("f")),
            1
        );
        assert!(refused("[0]>0?x:y", 1).contains("uses `y`"));
    }

    #[test]
    fn the_formula_is_stored_as_root_stores_it() {
        let f = Function1::new("f", "[0] * x + [1]", 0.0, 1.0, vec![1.0, 2.0]).expect("f");
        assert_eq!(f.formula(), "[p0]*x+[p1]");
        assert_eq!(f.title(), "[0] * x + [1]");
        assert_eq!(ndim(&f), 1);
        let c = Function1::new("c", "[0]", 0.0, 1.0, vec![1.0]).expect("c");
        assert_eq!(ndim(&c), 0, "a constant has no variable");
        let mut d = Function1::new("d", "x[0]*[1]", 0.0, 1.0, vec![0.0; 2]).expect("d");
        assert_eq!(d.formula(), "x[0]*[p1]");
        // The TF1's title changes; its TFormula's stays the expression.
        d.set_title("t");
        let o = d.to_dyn();
        assert_eq!(o.str("fTitle").ok(), Some("t"));
        let tformula = o.get("fFormula").and_then(Value::as_object);
        assert_eq!(
            tformula.and_then(|t| t.str("fTitle").ok()),
            Some("x[0]*[1]")
        );
        // `+ +` is a sum, not ROOT's linear parts once the spaces are out.
        let plus = Function1::new("p", "x + +[0]", 0.0, 1.0, vec![1.0]).expect("p");
        assert_eq!(plus.formula(), "x+ +[p0]");
    }

    #[test]
    fn what_root_would_reject_is_refused() {
        assert_eq!(
            refused("", 0),
            "the formula `` is empty: a function needs an expression, such as `[0]*x+[1]`"
        );
        assert_eq!(
            refused("  ", 0),
            "the formula `  ` is empty: a function needs an expression, such as `[0]*x+[1]`"
        );
        assert_eq!(
            refused("[0]*x+[1]", 3),
            "the formula `[0]*x+[1]` has 2 parameters (p0, p1), got 3 values: give one value \
             per parameter, in this order"
        );
        assert_eq!(
            refused("x", 1),
            "the formula `x` has 0 parameters, got 1 value: give one value per parameter, in \
             this order"
        );
        assert_eq!(
            refused("[0]*x+[1]", 1),
            "the formula `[0]*x+[1]` has a parameter `[1]`, so at least 2 parameters (`p0` to \
             `p1`), got 1 value: give one value per parameter"
        );
        // A large number is refused before anything is made of it.
        assert!(refused("[1000000000]", 1).contains("at least 1000000001 parameters"));
        let e = Function1::new("f", "x", 1.0, 1.0, vec![]).expect_err("empty domain");
        assert_eq!(
            e.to_string(),
            "the domain [1, 1] of the function `f`: give xmin below xmax, both finite"
        );
        assert!(Function1::new("f", "x", 0.0, f64::INFINITY, vec![]).is_err());
        assert!(Function1::new("f", "x", f64::NAN, 1.0, vec![]).is_err());
        assert!(Function1::new("f", "x", 2.0, 1.0, vec![]).is_err());
    }

    #[test]
    fn what_rhizoid_cannot_count_is_refused() {
        assert_eq!(
            refused("[0]*y", 1),
            "the formula `[0]*y` uses `y`: a TF1 is a function of x alone (`x` or `x[0]`)"
        );
        assert_eq!(
            refused("x[1]", 0),
            "the formula `x[1]` uses `x[1]`: a TF1 is a function of x alone (`x` or `x[0]`)"
        );
        assert_eq!(
            refused("t*[0]", 1),
            "the formula `t*[0]` uses `t`: a TF1 is a function of x alone (`x` or `x[0]`)"
        );
        assert_eq!(
            refused("gaus", 3),
            "the formula `gaus` uses ROOT's shortcut `gaus`, whose parameters ROOT adds and \
             rhizoid does not: write it out with its parameters in brackets, as \
             `TFormula::GetExpFormula` shows it (`gaus` is \
             `[Constant]*exp(-0.5*((x-[Mean])/[Sigma])*((x-[Mean])/[Sigma]))`)"
        );
        // ROOT reads a shortcut inside a longer name too.
        assert_eq!(
            refused("[0]*polar(x)", 1),
            "the formula `[0]*polar(x)` uses `polar`, where ROOT reads its shortcut `pol`, \
             whose parameters ROOT adds and rhizoid does not: write it out with its parameters \
             in brackets, as `TFormula::GetExpFormula` shows it (`gaus` is \
             `[Constant]*exp(-0.5*((x-[Mean])/[Sigma])*((x-[Mean])/[Sigma]))`)"
        );
        for shortcut in [
            "gausn(0)",
            "pol2",
            "x*expo",
            "cheb3",
            "landau",
            "xygaus",
            "CONV(f,g)",
            "NSUM(f,g)",
            "exponent(x)",
        ] {
            assert!(refused(shortcut, 0).contains("shortcut"), "{shortcut}");
        }
        // In brackets, a name is a parameter's; `CONV` is a shortcut alone.
        assert_eq!(names("[gaus]*x", 1), ["gaus"]);
        assert_eq!(names("[0]*CONVEX(x)", 1), ["p0"]);
        assert_eq!(
            refused("x ++ x*x", 0),
            "the formula `x ++ x*x` has linear parts (`++`), which rhizoid does not write: \
             write the sum with `+`"
        );
        assert_eq!(
            refused("[0..2]*x", 3),
            "the formula `[0..2]*x` has a range of parameters `[0..2]`: write each parameter, \
             `[0]`, …, `[2]`"
        );
        assert_eq!(
            refused("[](double*x,double*p){return p[0]*x[0];}", 1),
            "the formula `[](double*x,double*p){return p[0]*x[0];}` has an empty parameter \
             name `[]` (a lambda expression?): rhizoid writes formulas only; name each \
             parameter, as `[0]` or `[name]`"
        );
        assert_eq!(
            refused("[a**b]*x", 1),
            "the formula `[a**b]*x` has a parameter name `[a**b]` with `**`, which ROOT \
             rewrites: name it without"
        );
        assert!(refused("[a--b]*x", 1).contains("with `--`"));
        assert_eq!(
            refused("[0]*x+[1", 2),
            "the formula `[0]*x+[1` has a `[` not closed by `]`: `[1`"
        );
        assert_eq!(
            refused("x+\"a", 0),
            "the formula `x+\"a` has a `\"` not closed: `\"a`"
        );
        assert_eq!(
            refused("[01]*x", 2),
            "the formula `[01]*x` numbers a parameter `[01]` with a leading zero: write `[1]`"
        );
        assert!(refused("[p007]", 1).contains("write `[p7]`"));
        assert!(refused("[00]", 1).contains("write `[0]`"));
        assert_eq!(
            refused("[p3000000000]", 1),
            "the formula `[p3000000000]` numbers a parameter `[p3000000000]` beyond ROOT's \
             2147483647"
        );
        assert!(refused("[p99999999999]", 1).contains("beyond ROOT's 2147483647"));
    }

    #[test]
    fn values_per_parameter_are_checked() {
        let mut f = Function1::new("line", "[0]*x+[1]", 0.0, 1.0, vec![1.0, 2.0]).expect("f");
        let message = |e: Error| e.to_string();
        assert_eq!(
            message(f.set_par_errors(vec![0.1]).expect_err("one error")),
            "the function `line` has 2 parameters, got 1 error: give one per parameter"
        );
        assert_eq!(
            message(f.set_parameters(vec![1.0; 3]).expect_err("three")),
            "the function `line` has 2 parameters, got 3 values: give one per parameter"
        );
        assert_eq!(
            message(f.set_par_limits(vec![0.0], vec![0.0; 2]).expect_err("min")),
            "the function `line` has 2 parameters, got 1 lower limit: give one per parameter"
        );
        assert_eq!(
            message(f.set_par_limits(vec![0.0; 2], vec![]).expect_err("max")),
            "the function `line` has 2 parameters, got 0 upper limits: give one per parameter"
        );
        assert_eq!(
            message(f.set_npx(3).expect_err("too few")),
            "3 points to draw the function `line` with: give 4 to 10000000, what \
             `TF1::SetNpx` takes"
        );
        assert!(f.set_npx(10_000_001).is_err());
        f.set_npx(4).expect("fewest");
        f.set_npx(10_000_000).expect("most");
        assert_eq!(f.npx(), 10_000_000);
        assert_eq!(
            message(f.set_saved(vec![1.0], 0.0, 1.0).expect_err("one")),
            "1 value to save from the function `line`: save at least two, at xmin and xmax"
        );
        assert_eq!(
            message(f.set_saved(vec![1.0, 2.0], 1.0, 0.0).expect_err("reversed")),
            "the domain [1, 0] of the values saved from the function `line`: give xmin below \
             xmax, both finite"
        );
        f.set_saved(vec![1.0, 2.0, 3.0], 0.0, 1.0).expect("saved");
        assert_eq!(f.saved(), [1.0, 2.0, 3.0, 0.0, 1.0]);
    }

    fn fixture_line() -> (crate::File, Function1) {
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_hists.root");
        let file = crate::File::open(&path).expect("open");
        let line = file.get::<Function1>("line").expect("line");
        (file, line)
    }

    /// The function of the ROOT-written fixture, built: ROOT's bytes.
    #[test]
    fn a_built_function_is_written_as_root_writes_it() {
        use crate::core::buffer::{RBuffer, WBuffer};
        use crate::core::key::KeyHeader;
        use crate::streamer::Encoder;
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_hists.root");
        let bytes = std::fs::read(&path).expect("read");
        let (file, _) = fixture_line();
        let key = file.keys().find(|k| k.name() == "line").expect("line");
        let at = usize::try_from(key.offset().get()).expect("small");
        let header =
            KeyHeader::decode(&mut RBuffer::new(&bytes[at..], 0).at(key.offset())).expect("key");
        let raw = file.root().read_raw("line;1").expect("raw");
        let mut line =
            Function1::new("line", "[0]*x+[1]", -1.0, 7.0, vec![1.5, -0.25]).expect("line");
        line.set_par_errors(vec![0.1, 0.0]).expect("errors");
        let mut w = WBuffer::with_origin(u32::from(header.key_len));
        Encoder::new(crate::streamer::builtin())
            .top(&mut w, &line.to_dyn())
            .expect("encode");
        let ours = w.into_inner();
        assert_eq!(ours.len(), raw.len());
        // But for a `bool` ROOT stored as a byte other than 0 or 1, read
        // as true (`TFormula::fAllParametersSetted`, uninitialized there).
        for (i, (a, b)) in ours.iter().zip(&raw).enumerate() {
            assert!(a == b || (*a == 1 && *b > 1), "byte {i}: {a}, ROOT {b}");
        }
    }

    #[test]
    fn a_function_read_is_changed_and_written_back() {
        let (_file, mut line) = fixture_line();
        assert_eq!(line.npx(), 100);
        assert_eq!(line.saved(), [0.0; 0]);
        assert_eq!(line.par_limits(), (&[0.0, 0.0][..], &[0.0, 0.0][..]));
        line.set_parameters(vec![2.0, 3.0]).expect("values");
        line.set_npx(50).expect("npx");
        line.set_saved(vec![1.0, 2.0], -1.0, 7.0).expect("saved");
        line.set_par_limits(vec![0.0, 1.0], vec![5.0, 4.0])
            .expect("limits");
        line.set_title("t");
        let back = Function1::from_dyn(&line.to_dyn()).expect("back");
        assert_eq!(back.parameters(), [2.0, 3.0]);
        assert_eq!(back.npx(), 50);
        assert_eq!(back.saved(), [1.0, 2.0, -1.0, 7.0]);
        assert_eq!(back.par_limits(), (&[0.0, 1.0][..], &[5.0, 4.0][..]));
        assert_eq!((back.title(), back.formula()), ("t", "[p0]*x+[p1]"));
    }

    /// A function in C++ code keeps its parameters in `fParams`.
    #[test]
    fn a_function_in_cpp_code_has_its_parameters_written_back() {
        let params = DynObject::new("TF1Parameters")
            .with("fParameters", vec![1.0, 2.0])
            .with("fParNames", Value::List(vec!["a".into(), "b".into()]));
        let obj = DynObject::new("TF1")
            .with("fName", "cpp")
            .with("fTitle", "cpp")
            .with("fXmin", 0.0)
            .with("fXmax", 1.0)
            .with("fNpx", 100_i32)
            .with("fNDF", 0_i32)
            .with("fChisquare", 0.0)
            .with("fSave", vec![5.0, 6.0, 0.0, 1.0])
            .with("fFormula", Value::Null)
            .with("fParams", params);
        let mut f = Function1::from_dyn(&obj).expect("read");
        assert_eq!(f.par_names(), ["a", "b"]);
        assert_eq!(f.formula(), "");
        f.set_parameters(vec![3.0, 4.0]).expect("values");
        let back = Function1::from_dyn(&f.to_dyn()).expect("back");
        assert_eq!(back.parameters(), [3.0, 4.0]);
        assert_eq!(back.saved(), [5.0, 6.0, 0.0, 1.0]);
        assert!(matches!(back.to_dyn().get("fFormula"), Some(Value::Null)));
    }

    #[test]
    fn a_built_function_reads_back_through_dyn() {
        let mut f =
            Function1::new("e", "[norm]*exp(-x/[tau])", 0.0, 5.0, vec![2.0, 1.5]).expect("f");
        f.set_par_errors(vec![0.1, 0.2]).expect("errors");
        f.set_par_limits(vec![0.0, 0.5], vec![10.0, 3.0])
            .expect("limits");
        f.set_npx(200).expect("npx");
        f.set_saved(vec![2.0, 1.0, 0.5], 0.0, 5.0).expect("saved");
        f.set_fit(3.5, 7);
        f.set_title("decay");
        let back = Function1::from_dyn(&f.to_dyn()).expect("back");
        assert_eq!(back.par_names(), ["norm", "tau"]);
        assert_eq!(back.parameters(), [2.0, 1.5]);
        assert_eq!(back.par_errors(), [0.1, 0.2]);
        assert_eq!(back.par_limits(), (&[0.0, 0.5][..], &[10.0, 3.0][..]));
        assert_eq!(back.saved(), [2.0, 1.0, 0.5, 0.0, 5.0]);
        assert_eq!((back.npx(), back.chisquare(), back.ndf()), (200, 3.5, 7));
        assert_eq!(
            (back.name(), back.title(), back.formula()),
            ("e", "decay", "[norm]*exp(-x/[tau])")
        );
        assert_eq!(back.domain(), (0.0, 5.0));
        // Read, changed and written again: the change is kept.
        let mut again = back.clone();
        again.set_parameters(vec![4.0, 2.5]).expect("values");
        let again = Function1::from_dyn(&again.to_dyn()).expect("again");
        assert_eq!(again.parameters(), [4.0, 2.5]);
        assert_eq!(again.par_errors(), [0.1, 0.2]);
    }
}
