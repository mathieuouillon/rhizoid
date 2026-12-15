//! Functions as data: [`Function1`].

mod formula;

use formula::Formula;

use crate::core::error::{Error, Result};
use crate::streamer::{DynObject, FromDyn, RootClass, ToDyn, Value};

/// The fewest and most points ROOT draws a function with (`TF1::SetNpx`).
const NPX: (i32, i32) = (4, 10_000_000);

/// `TF1::EFType`: a formula, a function in C++ code (here: of sampled
/// points only), a composition (`CONV`).
const FORMULA: i32 = 0;
const SAMPLED: i32 = 1;
const COMPOSITION: i32 = 5;

/// The share of the range a convolution adds on each side
/// (`TF1Convolution::fgExtraRangeFraction`).
const CONVOLUTION_EXTRA_RANGE: f64 = 0.1;
/// The points of a convolution's FFT (`TF1Convolution::fNofPoints`).
const CONVOLUTION_POINTS: i32 = 10_000;

/// A one-dimensional function (`TF1`), as stored: its formula, parameters
/// with their errors, limits and names, its domain, the number of points it
/// is drawn with, values saved from it, and the result of the fit that set
/// the parameters. A data model: **it does not evaluate the formula**.
///
/// Read from a file (on its own, or with [`Hist1::functions`](super::Hist1::functions)),
/// a function is written back with what the model does not expose (line
/// colours, a function defined in C++ code) unchanged.
///
/// Built, it is a formula ([`new`](Self::new)), which ROOT parses and
/// compiles when it reads the function, as it does for its own, or values
/// sampled at evenly spaced points ([`sampled`](Self::sampled)), which ROOT
/// interpolates. What only evaluating the formula would give (values saved
/// from it), the result of a fit (errors of the parameters, χ², degrees of
/// freedom) and the limits a fit uses are written only if the caller sets
/// them. A function defined in C++ code cannot be built: ROOT needs its
/// code to evaluate it, and a file holds only its values (read, it is
/// written back).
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
///
/// // ROOT's shortcuts, expanded and named as ROOT does.
/// let peak = Function1::new("peak", "gaus", -5.0, 5.0, vec![10.0, 0.0, 1.5])?;
/// assert_eq!(peak.par_names(), ["Constant", "Mean", "Sigma"]);
/// assert_eq!(
///     peak.formula(),
///     "[Constant]*exp(-0.5*((x-[Mean])/[Sigma])*((x-[Mean])/[Sigma]))"
/// );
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
        /// What ROOT makes of it, besides its text and parameter names
        /// (the model's): its number of variables, bits, shortcut number
        /// and linear parts.
        formula: Box<Formula>,
    },
    /// Built from values at evenly spaced points.
    Sampled,
    /// Built from `CONV(f,g)`.
    Convolution(Box<Convolution>),
}

/// A convolution, `CONV(f,g)`: the two functions, as `TF1` builds them
/// from their expressions, and which parameter of the second is dropped.
#[derive(Clone, Debug, PartialEq)]
struct Convolution {
    first: Function1,
    second: Function1,
    /// The `Constant` of the second function, fixed to 1, when both have
    /// one: the product of the two is the first's.
    constant: Option<usize>,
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
    /// ROOT's shortcuts are expanded as ROOT expands them, with the
    /// parameters they add: `gaus`, `expo`, `landau`, `crystalball`,
    /// `breitwigner`, `chebN` (0 to 10), `polN`, normalized with an `n`
    /// (`gausn`, `landaun`, `crystalballn`), the first of their parameters
    /// numbered in parentheses (`gaus(0)+expo(3)`), as `xgaus` or
    /// `gaus[x]`, or of x twice (`gaus[x,x]`, `bigaus[x,x]`). A shortcut
    /// alone names its parameters as ROOT does (`Constant`, `Mean`,
    /// `Sigma`; `Constant`, `MeanX`, `SigmaX`, `MeanY`, `SigmaY` for
    /// `gaus[x,x]`, and `Rho` for `bigaus[x,x]`). Linear parts, `x++sin(x)`, are a sum
    /// of the parts each multiplied by a parameter, kept as ROOT keeps them
    /// for linear fits. `CONV(f,g)` is the convolution of two functions,
    /// each an expression of its own, which ROOT computes when it evaluates
    /// it; its parameters are those of both, the second's `Constant`
    /// dropped when both have one (`CONV(expo,gaus)`: `Constant`, `Slope`,
    /// `Mean`, `Sigma`).
    ///
    /// The values are needed here, not only after: `[N]` and shortcuts make
    /// parameters, and the number of values bounds them.
    ///
    /// ROOT compiles the expression when it reads the function. rhizoid does
    /// not compile or evaluate it; it rewrites it as ROOT does and checks
    /// what it can without that. An expression that is not valid C++, or
    /// that calls a function ROOT does not know, is an error in ROOT, when
    /// ROOT reads it. A bare name in it can also be a function ROOT has
    /// read before, as for ROOT's own files.
    ///
    /// # Errors
    ///
    /// `InvalidInput`, saying why and what to write instead, if the
    /// expression is empty; if `parameters` does not give one value per
    /// parameter; if `xmin` is not below `xmax`, or either is not finite; if
    /// the expression uses a variable other than x (`y`, `z`, `t`, `x[1]`,
    /// `xygaus`); a shortcut ROOT would expand into a different function,
    /// or not at all (`polar`, `pol1+pol10`, `gaus(x,[0],[1],[2])`,
    /// `expon`, `breitwignern`, `cheb11`, a shortcut next to `++`), or
    /// whose parameters ROOT would misname (a shortcut alone numbered from
    /// other than 0, `gaus(2)`); a range of parameters (`[0..2]`); linear
    /// parts with parameters of their own, a power, or an empty part
    /// (`x++`); `NSUM(…)`, whose terms ROOT normalizes by integrals that
    /// only evaluating them gives; `CONV` with other than two non-empty
    /// functions, or `CONV` or `NSUM` inside an expression; a lambda
    /// expression (`[](…)`); brackets that do not match (`gaus)`, `(x`,
    /// `{(x})`, counted in strings too), on which ROOT crashes or which it
    /// does not compile, or `++` inside brackets (`sin(x++1)`); an operator
    /// without a value where it needs one (`x+`, `*x`, `2^^^3`, `x!`), an
    /// empty argument (`max(x,)`) or empty brackets (`x*()`); a power
    /// beside a comma or the `:` of `?:` (`max(x^2,3)`), which ROOT takes
    /// into the power (`max(pow(x,2,3))`), to be written in parentheses
    /// (`max((x^2),3)`); a power that starts with `!`, two signs or a sign
    /// and `(` (`x^-(x+1)`, which ROOT makes `pow(x,-(x)+1)`), to be
    /// written in parentheses (`x^(-(x+1))`); braces anywhere but around
    /// the whole expression (`{x}+1`), which ROOT compiles but does not
    /// store; a parameter name with `**`, `--`, `++`, `^` or `@` (which
    /// ROOT rewrites); or a parameter numbered with a leading zero (`[01]`)
    /// or beyond 2147483647.
    pub fn new(
        name: impl Into<String>,
        expression: impl Into<String>,
        xmin: f64,
        xmax: f64,
        parameters: Vec<f64>,
    ) -> Result<Self> {
        let expression = expression.into();
        let name = name.into();
        let refuse =
            |why: String| Error::invalid_input(format!("the formula `{expression}` {why}"));
        let count = parameters.len();
        let (formula, names, source) = if let Some(inner) = composition(&expression, "CONV") {
            let (f, g) = convolution_arguments(inner).map_err(refuse)?;
            let part = |expression: String, values: usize| -> Result<Function1> {
                let formula = formula::parse(&expression, values).map_err(refuse)?;
                let n = formula.names.len();
                Ok(Self::from_formula(
                    &expression,
                    expression.clone(),
                    formula,
                    (xmin, xmax),
                    vec![0.0; n],
                ))
            };
            let (first, second) = (part(f, count)?, part(g, count)?);
            let has_constant = |f: &Function1| f.par_names.iter().position(|n| n == "Constant");
            let constant = has_constant(&first).and(has_constant(&second));
            let names: Vec<String> = first
                .par_names
                .iter()
                .chain(
                    second
                        .par_names
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| Some(*i) != constant)
                        .map(|(_, n)| n),
                )
                .cloned()
                .collect();
            let conv = Convolution {
                first,
                second,
                constant,
            };
            (String::new(), names, Source::Convolution(Box::new(conv)))
        } else if composition(&expression, "NSUM").is_some() {
            return Err(refuse(
                "is a sum of functions normalized by ROOT (`NSUM`): ROOT stores the integral of \
                 each term over the range, which only evaluating the terms gives, and rhizoid \
                 does not evaluate formulas; write the sum as a formula, each term divided by \
                 its integral"
                    .into(),
            ));
        } else {
            let mut formula = formula::parse(&expression, count).map_err(refuse)?;
            let text = std::mem::take(&mut formula.text);
            let names = std::mem::take(&mut formula.names);
            let source = Source::Built {
                expression: expression.clone(),
                formula: Box::new(formula),
            };
            (text, names, source)
        };
        if names.len() != count {
            let listed = if names.is_empty() {
                String::new()
            } else {
                format!(" ({})", names.join(", "))
            };
            return Err(refuse(format!(
                "has {}{listed}, got {}: give one value per parameter, in this order",
                plural(names.len(), "parameter"),
                plural(count, "value"),
            )));
        }
        check_domain(&format!("the function `{name}`"), xmin, xmax)?;
        Ok(Self {
            name,
            title: expression,
            formula,
            parameters,
            par_errors: vec![0.0; count],
            par_min: vec![0.0; count],
            par_max: vec![0.0; count],
            par_names: names,
            domain: (xmin, xmax),
            npx: 100,
            saved: Vec::new(),
            chisquare: 0.0,
            ndf: 0,
            source,
        })
    }

    /// A function of values at evenly spaced points: `values[i]` at
    /// `xmin + i·(xmax − xmin)/(values.len() − 1)`, over `[xmin, xmax]`. ROOT
    /// draws and evaluates it from them, interpolating linearly between
    /// two points (`TF1::GetSave`), and is 0 outside the range: what ROOT
    /// writes for a function defined in C++ code, without the code. It has
    /// no formula and no parameters, and its title is its name. Its
    /// [`npx`](Self::npx) is `values.len() − 1`, at least 4 and at most
    /// 10 000 000; ROOT evaluates it from the values whatever `npx` is.
    /// [`set_saved`](Self::set_saved) replaces the values, and their range.
    ///
    /// # Errors
    ///
    /// `InvalidInput` with fewer than two values, or unless `xmin` is below
    /// `xmax` and both are finite.
    pub fn sampled(
        name: impl Into<String>,
        values: Vec<f64>,
        xmin: f64,
        xmax: f64,
    ) -> Result<Self> {
        let name = name.into();
        let npx = i32::try_from(values.len().saturating_sub(1))
            .unwrap_or(i32::MAX)
            .clamp(NPX.0, NPX.1);
        check_domain(&format!("the function `{name}`"), xmin, xmax)?;
        let mut f = Self {
            title: name.clone(),
            name,
            formula: String::new(),
            parameters: Vec::new(),
            par_errors: Vec::new(),
            par_min: Vec::new(),
            par_max: Vec::new(),
            par_names: Vec::new(),
            domain: (xmin, xmax),
            npx,
            saved: Vec::new(),
            chisquare: 0.0,
            ndf: 0,
            source: Source::Sampled,
        };
        f.set_saved(values, xmin, xmax)?;
        Ok(f)
    }

    /// A function built from a formula already parsed, with zeros for
    /// what a fit sets: a part of a convolution.
    fn from_formula(
        name: &str,
        expression: String,
        mut formula: Formula,
        domain: (f64, f64),
        parameters: Vec<f64>,
    ) -> Self {
        let n = parameters.len();
        Self {
            name: name.to_owned(),
            title: expression.clone(),
            formula: std::mem::take(&mut formula.text),
            parameters,
            par_errors: vec![0.0; n],
            par_min: vec![0.0; n],
            par_max: vec![0.0; n],
            par_names: std::mem::take(&mut formula.names),
            domain,
            npx: 100,
            saved: Vec::new(),
            chisquare: 0.0,
            ndf: 0,
            source: Source::Built {
                expression,
                formula: Box::new(formula),
            },
        }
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

    /// The formula, as stored: as ROOT rewrites the expression, without
    /// spaces, its shortcuts expanded, numbered parameters named
    /// (`[p0]*x+[p1]`), powers as functions (`x^2` is `TMath::Sq(x)`).
    /// Empty for functions defined in C++ code, of sampled points and
    /// convolutions.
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
    /// code, or made with [`sampled`](Self::sampled), from them, and a
    /// formula from its formula.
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

/// The expression inside `NAME(…)`, when that is the whole expression: how
/// `TF1` finds a composition (`CONV(f,g)`, `NSUM(…)`).
fn composition<'a>(expression: &'a str, name: &str) -> Option<&'a str> {
    expression
        .strip_prefix(name)?
        .strip_prefix('(')?
        .strip_suffix(')')
}

/// The two functions of `CONV(f,g)`, without spaces, as `TF1` splits them:
/// at the one comma outside parentheses.
fn convolution_arguments(inner: &str) -> core::result::Result<(String, String), String> {
    let mut depth: i64 = 0;
    let mut comma = None;
    for (i, c) in inner.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' if depth == 0 => {
                if comma.is_some() {
                    return Err(
                        "passes `CONV` more than two functions: give two, as `CONV(f,g)`".into(),
                    );
                }
                comma = Some(i);
            }
            _ => {}
        }
    }
    let Some(i) = comma else {
        return Err("passes `CONV` one function: give two, as `CONV(f,g)`".into());
    };
    let dense = |s: &str| -> String { s.chars().filter(|&c| c != ' ').collect() };
    let (f, g) = (
        dense(inner.get(..i).unwrap_or_default()),
        dense(inner.get(i + 1..).unwrap_or_default()),
    );
    if f.is_empty() || g.is_empty() {
        return Err("passes `CONV` an empty function: give two, as `CONV(f,g)`".into());
    }
    Ok((f, g))
}

/// What `TF1`'s constructors make, but for the values of the model, which
/// are set after: the attributes they set, then the function as a
/// formula (`fFormula`), parameters of its own (`fParams`) or a
/// composition (`fComposition`).
fn tf1(npar: usize, kind: i32, formula: Value, params: Value, composition: Value) -> DynObject {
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
        .with("fNpar", i32::try_from(npar).unwrap_or(i32::MAX))
        .with("fNdim", 1_i32)
        .with("fType", kind)
        .with("fNpfits", 0_i32)
        .with("fMinimum", -1111.0)
        .with("fMaximum", -1111.0)
        .with("fNormalized", false)
        .with("fNormIntegral", 0.0)
        .with("fFormula", formula)
        .with("fParams", params)
        .with("fComposition", composition)
}

/// The `TFormula` ROOT makes of an expression (its title): its text, its
/// parameters (by name, in ROOT's order, with the index of their value)
/// and what else ROOT records. Its values are set after.
fn tformula(name: &str, title: &str, text: &str, names: &[String], f: &Formula) -> DynObject {
    let params: Vec<Value> = formula::root_order(names)
        .into_iter()
        .map(|(name, index)| {
            DynObject::new("pair<TString,int>")
                .with("first", name)
                .with("second", i32::try_from(index).unwrap_or(i32::MAX))
                .into()
        })
        .collect();
    let parts: Vec<Value> = f
        .linear_parts
        .iter()
        .enumerate()
        .map(|(i, (title, part))| {
            tformula(
                &format!("__linear{}", i + 1),
                title,
                &part.text,
                &part.names,
                part,
            )
            .into()
        })
        .collect();
    DynObject::new("TFormula")
        .with("fBits", f.bits)
        .with("fName", name)
        .with("fTitle", title)
        .with("fClingParameters", Vec::<f64>::new())
        .with("fAllParametersSetted", true)
        .with("fParams", Value::List(params))
        .with("fFormula", text)
        .with("fNdim", f.ndim)
        .with("fNumber", f.number)
        .with("fLinearParts", Value::List(parts))
        .with("fVectorized", false)
}

/// The parameters of a function that is not a formula (`TF1Parameters`):
/// their names; their values are set after.
fn tf1_parameters(names: &[String]) -> Value {
    DynObject::new("TF1Parameters")
        .with("fParameters", Vec::<f64>::new())
        .with(
            "fParNames",
            Value::List(names.iter().map(|n| n.as_str().into()).collect()),
        )
        .into()
}

impl Function1 {
    /// The `TF1Convolution` of `CONV(f,g)` with the parameters of the
    /// model: the two functions with theirs (the second's `Constant` fixed
    /// to 1), over the range widened by a tenth on each side, as
    /// `TF1Convolution` and `TF1::SetParameters` leave it.
    fn convolution(&self, c: &Convolution) -> DynObject {
        let n1 = c.first.parameters.len();
        let first_values = self.parameters.get(..n1).unwrap_or_default().to_vec();
        let mut rest = self.parameters.get(n1..).unwrap_or_default().iter();
        let second_values: Vec<f64> = (0..c.second.parameters.len())
            .map(|k| {
                if Some(k) == c.constant {
                    1.0
                } else {
                    rest.next().copied().unwrap_or(0.0)
                }
            })
            .collect();
        let mut first = c.first.clone();
        first.parameters.clone_from(&first_values);
        let mut second = c.second.clone();
        second.parameters.clone_from(&second_values);
        if let Some(k) = c.constant {
            // `TF1::FixParameter(k, 1)`.
            for limit in [second.par_min.get_mut(k), second.par_max.get_mut(k)]
                .into_iter()
                .flatten()
            {
                *limit = 1.0;
            }
        }
        // Not in ROOT's list of functions (`kNotGlobal`).
        let part = |f: &Function1| -> Value {
            let mut o = f.to_dyn();
            o.set("fBits", formula::NOT_GLOBAL);
            o.into()
        };
        let second_kept: Vec<f64> = second_values
            .iter()
            .enumerate()
            .filter(|(k, _)| Some(*k) != c.constant)
            .map(|(_, v)| *v)
            .collect();
        let (lo, hi) = c.first.domain;
        let range = hi - lo;
        let count = |n: usize| i32::try_from(n).unwrap_or(i32::MAX);
        DynObject::new("TF1Convolution")
            .with("fBits", 0_u32)
            .with("fFunction1", part(&first))
            .with("fFunction2", part(&second))
            .with("fParams1", first_values)
            .with("fParams2", second_kept.clone())
            .with(
                "fParNames",
                Value::List(self.par_names.iter().map(|n| n.as_str().into()).collect()),
            )
            .with("fXmin", lo - CONVOLUTION_EXTRA_RANGE * range)
            .with("fXmax", hi + CONVOLUTION_EXTRA_RANGE * range)
            .with("fNofParams1", count(n1))
            .with("fNofParams2", count(second_kept.len()))
            .with(
                "fCstIndex",
                c.constant.map_or(-1, |k| i32::try_from(k).unwrap_or(-1)),
            )
            .with("fNofPoints", CONVOLUTION_POINTS)
            .with("fFlagFFT", true)
    }
}

impl ToDyn for Function1 {
    /// The function read, or built, with the model's values.
    fn to_dyn(&self) -> DynObject {
        let mut o = match &self.source {
            Source::Read(origin) => (**origin).clone(),
            Source::Built {
                expression,
                formula,
            } => tf1(
                self.par_names.len(),
                FORMULA,
                tformula(
                    &self.name,
                    expression,
                    &self.formula,
                    &self.par_names,
                    formula,
                )
                .into(),
                Value::Null,
                Value::Null,
            ),
            Source::Sampled => tf1(0, SAMPLED, Value::Null, tf1_parameters(&[]), Value::Null),
            Source::Convolution(c) => tf1(
                self.par_names.len(),
                COMPOSITION,
                Value::Null,
                tf1_parameters(&self.par_names),
                self.convolution(c).into(),
            ),
        };
        // The parameters are in the formula, or in those of a function that
        // is not one.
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
        built(f).map_or(-1, |f| f.ndim)
    }

    /// What ROOT makes of a built formula, besides its text and names.
    fn built(f: &Function1) -> Option<&Formula> {
        match &f.source {
            Source::Built { formula, .. } => Some(formula),
            _ => None,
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
        assert_eq!(
            refused("[0]>0?x:y", 1),
            "the formula `[0]>0?x:y` uses `y`: a TF1 is a function of x alone (`x` or `x[0]`)"
        );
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
        assert_eq!(
            refused("[1000000000]", 1),
            "the formula `[1000000000]` has a parameter `[1000000000]`, so at least 1000000001 \
             parameters (`p0` to `p1000000000`), got 1 value: give one value per parameter"
        );
        let e = Function1::new("f", "x", 1.0, 1.0, vec![]).expect_err("empty domain");
        assert_eq!(
            e.to_string(),
            "the domain [1, 1] of the function `f`: give xmin below xmax, both finite"
        );
        for (xmin, xmax, shown) in [
            (0.0, f64::INFINITY, "[0, inf]"),
            (f64::NAN, 1.0, "[NaN, 1]"),
            (2.0, 1.0, "[2, 1]"),
        ] {
            let e = Function1::new("f", "x", xmin, xmax, vec![]).expect_err("domain");
            assert_eq!(
                e.to_string(),
                format!(
                    "the domain {shown} of the function `f`: give xmin below xmax, both finite"
                )
            );
        }
    }

    /// Brackets that do not match, which ROOT 6.42 crashes on or does not
    /// compile, when it builds the function and when it reads it.
    #[test]
    fn brackets_that_do_not_match_are_refused() {
        for (expression, closing, opening) in [
            ("gaus)", ")", "("),
            (")x)^2", ")", "("),
            ("x)", ")", "("),
            ("sin(x))", ")", "("),
            ("x+[0])", ")", "("),
            ("x]", "]", "["),
            ("x}", "}", "{"),
        ] {
            assert_eq!(
                refused(expression, 3),
                format!(
                    "the formula `{expression}` has a `{closing}` that closes nothing, in \
                     `{expression}`, on which ROOT 6.42 crashes: remove it, or open it with \
                     `{opening}`"
                )
            );
        }
        for (expression, open, closing, rest) in [
            ("(x", "(", ")", "(x"),
            ("sin(x", "(", ")", "(x"),
            ("((x)", "(", ")", "((x)"),
            ("[0]*(x+1", "(", ")", "(x+1"),
            ("{x", "{", "}", "{x"),
            ("gaus[x", "[", "]", "[x"),
        ] {
            assert_eq!(
                refused(expression, 1),
                format!(
                    "the formula `{expression}` has a `{open}` not closed by `{closing}`: `{rest}`"
                )
            );
        }
        assert_eq!(
            refused("{(x})", 0),
            "the formula `{(x})` has a `}` where the `(` of `{(x})` is still open: close \
             brackets in the order they are opened"
        );
        // ROOT counts brackets in strings, closed or not.
        assert_eq!(
            refused("x+\"(\"", 0),
            "the formula `x+\"(\"` has a `(` not closed by `)`: `(\"` (ROOT counts brackets \
             in strings too)"
        );
        assert_eq!(
            refused("x+\"a", 0),
            "the formula `x+\"a` has a `\"` not closed: `\"a`"
        );
        assert_eq!(
            refused("x+\"a)\"", 0),
            "the formula `x+\"a)\"` has a `)` where the `\"` of `x+\"a)\"` is still open: \
             close brackets in the order they are opened (ROOT counts brackets in strings too)"
        );
        // A long expression is quoted around where it goes wrong.
        assert_eq!(
            refused("[0]*x+[1]*x*x+[2]*x*x*x)+[3]", 4),
            "the formula `[0]*x+[1]*x*x+[2]*x*x*x)+[3]` has a `)` that closes nothing, in \
             `*x+[2]*x*x*x)+[3]`, on which ROOT 6.42 crashes: remove it, or open it with `(`"
        );
        // `++` splits the expression where it is, brackets or not.
        for expression in ["(x++x)", "sin(x++1)"] {
            assert_eq!(
                refused(expression, 2),
                format!(
                    "the formula `{expression}` has linear parts (`++`) inside brackets: ROOT \
                     splits the whole expression at each `++`, so that one part opens what \
                     another closes, and crashes on it: write `++` only between whole parts, \
                     as `x++(x+1)`"
                )
            );
        }
        assert_eq!(names("x++(x+1)", 2), ["p0", "p1"]);
    }

    /// Operators without a value where they need one, and empty brackets
    /// or arguments: C++ does not compile them, and ROOT rewrites some
    /// into something else (`2^^^3` is `pow(2,pow(pow(,,3)))` to it).
    #[test]
    fn operators_without_their_values_are_refused() {
        for (expression, operator, around) in [
            ("2^^^3", "`^` (or `**`)", "2^^^3"),
            ("x^^2", "`^` (or `**`)", "x^^2"),
            ("x**^2", "`^` (or `**`)", "x^^2"),
            ("^x", "`^` (or `**`)", "^x"),
            ("*x", "`*`", "*x"),
            ("x+*2", "`*`", "x+*2"),
            ("x**/2", "`/`", "x^/2"),
            ("x//2", "`/`", "x//2"),
            ("x*(/2)", "`/`", "x*(/2)"),
            ("x?*1", "`*`", "x?*1"),
            ("x&&||1", "`||`", "x&&||1"),
            ("x++*2", "`*`", "x++*2"),
            ("max(x,*2)", "`*`", "max(x,*2)"),
        ] {
            assert_eq!(
                refused(expression, 0),
                format!(
                    "the formula `{expression}` has {operator} with no value before it, in \
                     `{around}`: give what it applies to"
                )
            );
        }
        for (expression, operator) in [("sin(x*)", "`*`"), ("max(x+,1)", "`+`"), ("x<(x-)", "`-`")]
        {
            assert_eq!(
                refused(expression, 0),
                format!(
                    "the formula `{expression}` has {operator} with no value after it, in \
                     `{expression}`: give what it applies to"
                )
            );
        }
        for (expression, operator) in [
            ("x+", "`+`"),
            ("x-", "`-`"),
            ("x**", "`^` (or `**`)"),
            ("x^", "`^` (or `**`)"),
            ("x>0?", "`?`"),
            ("x>0?1:", "`:`"),
            ("x%", "`%`"),
            ("x<", "`<`"),
            ("x>", "`>`"),
            ("x|", "`|`"),
            ("x&", "`&`"),
            ("x=", "`=`"),
            // A string or what is in brackets is one value, and what
            // follows it is read.
            ("\"a\"*", "`*`"),
            ("[a]*", "`*`"),
            // A call without arguments too.
            ("TMath::Pi()*", "`*`"),
            ("!", "`!`"),
            ("x,", "`,`"),
        ] {
            assert_eq!(
                refused(expression, 0),
                format!(
                    "the formula `{expression}` ends with {operator}, with no value after it: \
                     give what it applies to"
                )
            );
        }
        for expression in ["max(x,)", "sin(,x)", "f(x,,1)"] {
            assert_eq!(
                refused(expression, 0),
                format!(
                    "the formula `{expression}` has an empty argument, in `{expression}`: give \
                     each argument, or none"
                )
            );
        }
        for expression in ["x*()", "()"] {
            assert_eq!(
                refused(expression, 0),
                format!(
                    "the formula `{expression}` has `()` with nothing in it, in \
                     `{expression}`: give what goes inside"
                )
            );
        }
        // ROOT takes `{}` as no formula.
        for expression in ["{}", "{ {} }"] {
            assert_eq!(
                refused(expression, 0),
                format!(
                    "the formula `{expression}` is empty: a function needs an expression, \
                     such as `[0]*x+[1]`"
                )
            );
        }
        assert_eq!(
            refused("x!", 0),
            "the formula `x!` has `!` after a value, in `x!`: `!` comes before what it negates"
        );
        for expression in ["x++", "++x", "x++++x", "sin(x++)"] {
            assert!(
                refused(expression, 2).ends_with(
                    "has an empty linear part (`++` at an end, or twice): give each part, as \
                     `x++x*x`"
                ),
                "{expression}"
            );
        }
    }

    /// Braces anywhere but around the whole expression: ROOT 6.42
    /// compiles them as C++, and stores the formula without them, so that
    /// it reads another formula than it builds (`{x}+1` is `x+1`).
    #[test]
    fn braces_inside_the_expression_are_refused() {
        for (expression, around) in [
            ("{x}+1", "{x}+1"),
            ("x*{1}", "x*{1}"),
            ("({x})", "({x})"),
            ("{x}^2", "{x}^2"),
            ("x?1:{2}", "x?1:{2}"),
            ("x^{2,3}", "x^{2,3}"),
            ("max(x,{1,2})", "max(x,{1,2})"),
            ("{1,2}^x", "{1,2}^x"),
            ("std::max({x, 1.0})", "std::max({x,1.0})"),
            ("{x}{1}", "{x}{1}"),
            ("x+\"{}\"", "x+\"{}\""),
            ("{ {x}+1 }", "{{x}+1}"),
            // Quoted from the inner `{`, past the outer one.
            ("{ {x}+1+2+3+4+5+6+7+8+9 }", "{{x}+1+2+3+4+5"),
        ] {
            assert_eq!(
                refused(expression, 0),
                format!(
                    "the formula `{expression}` has braces inside the expression, in \
                     `{around}`: ROOT 6.42 compiles them as C++ when it builds the function, \
                     and stores the formula without them, so that it reads another formula \
                     from the file: write parentheses, or nothing, in their place"
                )
            );
        }
        for expression in ["{x,1}", "{{x^2,3}}"] {
            let text = expression.to_owned();
            assert_eq!(
                refused(expression, 0),
                format!(
                    "the formula `{expression}` has a comma in the braces around it, `{text}`, \
                     which ROOT 6.42 does not compile, and reads from the file without them, \
                     as another formula: write it without braces"
                )
            );
        }
        for (expression, formula) in [
            ("{x}", "x"),
            ("{(x)*2}", "(x)*2"),
            ("{max(x,1)}", "max(x,1)"),
        ] {
            let f = Function1::new("f", expression, 0.0, 1.0, vec![]).expect(expression);
            assert_eq!(f.formula(), formula);
        }
    }

    /// Powers that ROOT 6.42 ends too early, and builds into another
    /// function or none.
    #[test]
    fn powers_root_cuts_short_are_refused() {
        // ROOT takes one sign at most into a power, and skips a `(` just
        // after it: `x^!x` is `pow(x,)!x` to it, `x^--x` is `pow(x,-)-x`,
        // and `x^-(x+1)` is `pow(x,-(x)+1)`.
        for (expression, around) in [
            ("x^!x", "x^!x"),
            ("2**!x", "2^!x"),
            ("x^--x", "x^--x"),
            ("x^- -x", "x^--x"),
            ("x^+-2", "x^+-2"),
            ("x^-+2", "x^-+2"),
            ("x^-!x", "x^-!x"),
            ("x^-(x+1)", "x^-(x+1)"),
            ("x^+(x*2)", "x^+(x*2)"),
            ("x^-(-x)", "x^-(-x)"),
            ("x^-()", "x^-()"),
        ] {
            assert_eq!(
                refused(expression, 0),
                format!(
                    "the formula `{expression}` has a power that starts with `!`, with two \
                     signs or with a sign and `(`, in `{around}`, where ROOT 6.42 ends the \
                     power too early (`x^-(x+1)` is `pow(x,-(x)+1)` to it): put the whole \
                     power in parentheses, as `x^(-(x+1))`"
                )
            );
        }
    }

    /// What ROOT 6.42 reads: signs, `!`, `::`, `?:` (`a?:b` too), calls
    /// without arguments, numbers with an exponent.
    #[test]
    fn operators_with_their_values_are_taken() {
        for expression in [
            "-x",
            "x*-2",
            "x- -[0]",
            "x--2",
            "-x^-2",
            "x^-x",
            "x^+x",
            "x^(-(-x))",
            "x^(!x)",
            "x^-2*3",
            "x,1",
            // `::` after an operator; what is in brackets is one value.
            "x*::sin(x)",
            "[a!]*x",
            // That ROOT does not compile, but because of the string.
            "x+\"a!\"",
            "!x",
            "x!=1&&!(x>2)",
            "x<-1",
            "x>=1||x<=-1",
            "x>0?x:1",
            "x?:1",
            "TMath::Pi()*x",
            "1e-3*x+2E+4",
            "x[0]*[0]",
            "+x",
        ] {
            let values = usize::from(expression.contains("[0]") || expression.contains("[a"));
            Function1::new("f", expression, 0.0, 1.0, vec![0.0; values]).expect(expression);
        }
    }

    /// A power beside a comma or the `:` of `?:`: ROOT takes the comma
    /// into the power (`max(x^2,3)` is `max(pow(x,2,3))` to it), and reads
    /// it with the power in parentheses, as written.
    #[test]
    fn a_power_beside_a_comma_is_refused() {
        for (expression, power, root, written) in [
            ("max(x^2,3)", "x^2,3", "pow(x,2,3)", "x^2"),
            ("max(x^3,3.)", "x^3,3.", "pow(x,3,3.)", "x^3"),
            ("max(3,x^3)", "3,x^3", "pow(3,x,3)", "x^3"),
            ("pow(x^2,2)", "x^2,2", "pow(x,2,2)", "x^2"),
            ("TMath::Max(x,2**x)", "x,2^x", "pow(x,2,x)", "2^x"),
            ("max(x^2,x^3)", "2,x^3", "pow(2,x,3)", "x^3"),
            ("max(max(x^3,1),2)", "x^3,1", "pow(x,3,1)", "x^3"),
            ("max(1,x^-2)", "1,x^-2", "pow(1,x,-2)", "x^-2"),
            ("x^2,3", "x^2,3", "pow(x,2,3)", "x^2"),
            // After a call, which ROOT takes whole.
            (
                "max(x^sin(1),2)",
                "x^sin(1),2",
                "pow(x,sin(1),2)",
                "x^sin(1)",
            ),
            // After a parameter or a string, which are one value.
            ("max(x^[a],2)", "x^[a],2", "pow(x,[a],2)", "x^[a]"),
            ("max(x^\"a\",2)", "x^\"a\",2", "pow(x,\"a\",2)", "x^\"a\""),
        ] {
            assert_eq!(
                refused(expression, 0),
                format!(
                    "the formula `{expression}` has a power beside a comma, `{power}`, which \
                     ROOT 6.42 reads as one power, `{root}`, as a comma does not end what it \
                     raises: put the power in parentheses, as `({written})`"
                )
            );
        }
        for (expression, power, root, written) in [
            ("x>0?x^2:1", "x^2:1", "pow(x,2:1)", "x^2"),
            ("x>0?1:x^2", "1:x^2", "TMath::Sq(1:x)", "x^2"),
        ] {
            assert_eq!(
                refused(expression, 0),
                format!(
                    "the formula `{expression}` has a power beside the `:` of `?:`, \
                     `{power}`, which ROOT 6.42 reads as one power, `{root}`, as the `:` of \
                     `?:` does not end what it raises: put the power in parentheses, as \
                     `({written})`"
                )
            );
        }
        // In parentheses, or with what is raised or the power in them.
        for (expression, formula) in [
            ("max((x^3),3.)", "max((pow(x,3)),3.)"),
            ("x>0?(x^2):1", "x>0?(TMath::Sq(x)):1"),
            ("max(x^(1+1),3)", "max(pow(x,(1+1)),3)"),
            ("x^max(1,2)", "pow(x,max(1,2))"),
            ("max(1,2)^x", "pow(max(1,2),x)"),
            ("TMath::Pi()^x", "pow(TMath::Pi(),x)"),
            ("x^TMath::Pi()", "pow(x,TMath::Pi())"),
            ("x>0?x:(x[0]^2)", "x>0?x:(TMath::Sq(x[0]))"),
            // A comma in a parameter's name is none.
            ("x^[a,b]", "pow(x,[a,b])"),
            ("[a,b]^x", "pow([a,b],x)"),
            // Nor in a string (which ROOT then does not compile).
            ("x^\"a,b\"", "pow(x,\"a,b\")"),
        ] {
            let values = usize::from(expression.contains("[a"));
            let f = Function1::new("f", expression, 0.0, 1.0, vec![0.0; values]).expect(expression);
            assert_eq!(f.formula(), formula);
        }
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
        // In brackets, a name is a parameter's; `CONV` is a shortcut alone.
        assert_eq!(names("[gaus]*x", 1), ["gaus"]);
        assert_eq!(names("[0]*CONVEX(x)", 1), ["p0"]);
        // A name with a shortcut's in it, which ROOT leaves alone.
        assert_eq!(names("[0]*exponent(x)+the_gaus(x)", 1), ["p0"]);
        assert_eq!(
            names("ROOT::Math::crystalball_function(x,1,2,3,[0])", 1),
            ["p0"]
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
        for (name, operator) in [("a--b", "--"), ("a^b", "^"), ("a++b", "++"), ("a@b", "@")] {
            assert_eq!(
                refused(&format!("[{name}]*x"), 1),
                format!(
                    "the formula `[{name}]*x` has a parameter name `[{name}]` with \
                     `{operator}`, which ROOT rewrites: name it without"
                )
            );
        }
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
        assert_eq!(
            refused("[p007]", 1),
            "the formula `[p007]` numbers a parameter `[p007]` with a leading zero: write `[p7]`"
        );
        assert_eq!(
            refused("[00]", 1),
            "the formula `[00]` numbers a parameter `[00]` with a leading zero: write `[0]`"
        );
        assert_eq!(
            refused("[p3000000000]", 1),
            "the formula `[p3000000000]` numbers a parameter `[p3000000000]` beyond ROOT's \
             2147483647"
        );
    }

    /// ROOT's shortcuts, expanded and named as ROOT 6.42 does (its output
    /// for each is in `root_function_kinds.root`, compared byte for byte
    /// below).
    #[test]
    fn shortcuts_are_expanded_as_root_expands_them() {
        let f = |e: &str, n: usize| Function1::new("f", e, -1.0, 1.0, vec![0.0; n]).expect(e);
        let gaus = f("gaus", 3);
        assert_eq!(gaus.par_names(), ["Constant", "Mean", "Sigma"]);
        let formula = built(&gaus).expect("built");
        assert_eq!(
            (formula.number, formula.bits, formula.ndim),
            (100, 0x400, 1)
        );
        let gausn = f("gausn", 3);
        assert_eq!(
            gausn.formula(),
            "[Constant]*exp(-0.5*((x-[Mean])/[Sigma])*((x-[Mean])/[Sigma]))/(sqrt(2*pi)*[Sigma])"
        );
        assert_eq!(built(&gausn).map(|f| f.bits), Some(0x4400));
        assert_eq!(f("expo", 2).par_names(), ["Constant", "Slope"]);
        assert_eq!(f("landau", 3).par_names(), ["Constant", "MPV", "Sigma"]);
        let ball = f("crystalball", 5);
        assert_eq!(
            ball.par_names(),
            ["Constant", "Mean", "Sigma", "Alpha", "N"]
        );
        // `fParams` is in ROOT's order: by name.
        assert_eq!(
            formula::root_order(ball.par_names()),
            [
                ("Alpha", 3),
                ("Constant", 0),
                ("Mean", 1),
                ("N", 4),
                ("Sigma", 2)
            ]
        );
        // `breitwigner` and `chebN` keep `p0`, … (ROOT numbers neither).
        let bw = f("breitwigner", 3);
        assert_eq!(bw.par_names(), ["p0", "p1", "p2"]);
        assert_eq!(
            bw.formula(),
            "[p0]*ROOT::Math::breitwigner_pdf(x,[p2],[p1])"
        );
        assert_eq!(built(&bw).map(|f| f.number), Some(0));
        assert_eq!(
            f("cheb3", 4).formula(),
            "ROOT::Math::Chebyshev3(x,[p0],[p1],[p2],[p3])"
        );
        // A polynomial alone is linear; `pol0` is a constant.
        let pol3 = f("pol3", 4);
        assert_eq!(
            pol3.formula(),
            "([p0]+[p1]*x+[p2]*TMath::Sq(x)+[p3]*pow(x,3))"
        );
        let formula = built(&pol3).expect("built");
        assert_eq!((formula.number, formula.bits), (303, 0x1_0400));
        assert_eq!(ndim(&f("pol0", 1)), 0);
        assert_eq!(f("pol", 1).formula(), "[p0]");
        assert_eq!(f("xpol2", 3).formula(), f("pol2", 3).formula());
        assert_eq!(f("pol2(1)", 4).formula(), "([p1]+[p2]*x+[p3]*TMath::Sq(x))");
        assert_eq!(f("xgaus", 3).formula(), gaus.formula());
        assert_eq!(f("gaus[x](0)", 3).formula(), gaus.formula());
        // In a sum, parameters are numbered, not named.
        let sum = f("gaus(0)+expo(3)", 5);
        assert_eq!(
            sum.formula(),
            "[p0]*exp(-0.5*((x-[p1])/[p2])*((x-[p1])/[p2]))+exp([p3]+[p4]*x)"
        );
        assert_eq!(built(&sum).map(|f| f.number), Some(0));
        assert_eq!(f("gaus+gaus", 3).par_names(), ["p0", "p1", "p2"]);
        assert_eq!(
            f("[a]*x^2+x**3-(x+1)^0.5", 1).formula(),
            "[a]*TMath::Sq(x)+pow(x,3)-pow((x+1),0.5)"
        );
        assert_eq!(f("x - -[0]", 1).formula(), "x- -[p0]");
        // ROOT stores the formula without braces, which are only taken
        // around the whole expression.
        assert_eq!(f("{ {x * 2} }", 0).formula(), "x*2");
    }

    #[test]
    fn shortcuts_root_would_expand_wrongly_are_refused() {
        let hint = "but does not expand it as written: write a shortcut alone, as `gaus`, \
                    `gausn` or `pol2`, or numbered in a sum, as `gaus(0)+expo(3)` (the number \
                    is that of its first parameter), or write the function out with its \
                    parameters in brackets";
        // ROOT would replace `pol1` inside `pol10`, and inside `pol1(3)`;
        // it rewrites `ygaus` inside a name too; a variable list is the
        // variables alone, or ROOT pastes shortcuts into shortcuts.
        for (expression, values, token, shortcut) in [
            ("[0]*polar(x)", 1, "polar(x)", "pol"),
            ("pol1+pol10", 13, "pol10", "pol"),
            ("pol1+pol1(3)", 5, "pol1(3)", "pol"),
            ("pol2(x,0)", 3, "pol2(x,0)", "pol"),
            ("pol(2)", 3, "pol(2)", "pol"),
            ("pol1(-1)", 2, "pol1(-1)", "pol"),
            ("gaus(x,[0],[1],[2])", 3, "gaus(x,[0],[1],[2])", "gaus"),
            ("gaus(03)", 6, "gaus(03)", "gaus"),
            ("gaus()", 3, "gaus()", "gaus"),
            ("gaus(-1)", 3, "gaus(-1)", "gaus"),
            ("gaus(a)", 3, "gaus(a)", "gaus"),
            ("xgausn", 3, "xgausn", "gaus"),
            ("[xgaus]*x", 1, "[xgaus]", "gaus"),
            ("mygaus(x)", 0, "mygaus(x)", "gaus"),
            ("gaus[x[0]]", 3, "gaus[x[0]]", "gaus"),
            ("gaus[gaus[gaus[x]]]", 3, "gaus[gaus[gaus[x]]]", "gaus"),
        ] {
            assert_eq!(
                refused(expression, values),
                format!(
                    "the formula `{expression}` uses `{token}`, where ROOT reads its shortcut \
                     `{shortcut}` {hint}"
                )
            );
        }
        // Nested this deep, ROOT's own expansion never ends.
        let deep = format!("{}x{}", "gaus[".repeat(1000), "]".repeat(1000));
        assert!(refused(&deep, 3).ends_with(hint));
        assert_eq!(
            refused("ypol2", 3),
            "the formula `ypol2` uses `ypol2`: a TF1 is a function of x alone (`x` or `x[0]`)"
        );
        for expression in ["xygaus", "gaus[y]", "x++y", "CONV(y,gaus)"] {
            assert_eq!(
                refused(expression, 5),
                format!(
                    "the formula `{expression}` uses `y`: a TF1 is a function of x alone \
                     (`x` or `x[0]`)"
                )
            );
        }
        assert_eq!(
            refused("gaus[x,y]", 3),
            "the formula `gaus[x,y]` has `gaus[x`, so at least 5 parameters, got 3 values: \
             give one value per parameter"
        );
        assert_eq!(
            refused("expon", 2),
            "the formula `expon` uses `expon`: ROOT's shortcut `expo` has no normalized form \
             (`expon`): write `expo`"
        );
        assert_eq!(
            refused("breitwignern", 5),
            "the formula `breitwignern` uses `breitwignern`, which ROOT 6.42 expands to a call \
             `ROOT::Math::breitwigner_pdf` does not take: write `breitwigner`, or the function \
             out"
        );
        assert_eq!(
            refused("cheb11", 12),
            "the formula `cheb11` uses `cheb11`, which ROOT reads as its shortcut but leaves \
             unexpanded: ROOT expands `cheb0` to `cheb10` only, no shortcut next to `++`, \
             and none after a parameter whose name has one in it (as `[pole]` or `[gaus]`); \
             write the function out, or rename the parameter"
        );
        for (expression, values, token) in [
            ("[gaus]*x+gaus", 4, "gaus"),
            ("[pole]*x+pol1", 3, "pol1"),
            ("x++gaus", 5, "gaus"),
            ("gaus++x", 4, "gaus"),
        ] {
            assert_eq!(
                refused(expression, values),
                format!(
                    "the formula `{expression}` uses `{token}`, which ROOT reads as its \
                     shortcut but leaves unexpanded: ROOT expands `cheb0` to `cheb10` only, \
                     no shortcut next to `++`, and none after a parameter whose name has one \
                     in it (as `[pole]` or `[gaus]`); write the function out, or rename the \
                     parameter"
                )
            );
        }
    }

    #[test]
    fn shortcut_numbers_and_powers_are_bounded() {
        // A shortcut alone numbered from other than 0: ROOT misnames it.
        assert_eq!(
            refused("gaus(2)", 5),
            "the formula `gaus(2)` is a shortcut alone whose first parameter is not `[0]`: ROOT \
             names its parameters from `[0]` on (`Constant` is `[0]`), not where they are, and \
             complains when it reads it; write the shortcut without a number, or with `(0)`"
        );
        assert_eq!(
            refused("expo(1)", 3),
            "the formula `expo(1)` is a shortcut alone whose first parameter is not `[0]`: ROOT \
             names its parameters from `[0]` on (`Constant` is `[0]`), not where they are, and \
             complains when it reads it; write the shortcut without a number, or with `(0)`"
        );
        // What a shortcut makes is bounded by the values given.
        assert_eq!(
            refused("gaus", 1),
            "the formula `gaus` has `gaus`, so at least 3 parameters, got 1 value: give one \
             value per parameter"
        );
        assert_eq!(
            refused("pol1000000000", 3),
            "the formula `pol1000000000` has `pol1000000000`, so at least 1000000001 \
             parameters, got 3 values: give one value per parameter"
        );
        assert_eq!(
            refused("gaus(2147483647)", 3),
            "the formula `gaus(2147483647)` has `gaus(2147483647)`, so at least 2147483650 \
             parameters, got 3 values: give one value per parameter"
        );
        assert_eq!(
            refused("gaus(2147483648)", 3),
            "the formula `gaus(2147483648)` numbers a shortcut's parameters from \
             `2147483648`, beyond ROOT's 2147483647"
        );
        assert_eq!(
            refused("x^", 0),
            "the formula `x^` ends with `^` (or `**`), with no value after it: give what it \
             applies to"
        );
        assert_eq!(
            refused("^x", 0),
            "the formula `^x` has `^` (or `**`) with no value before it, in `^x`: give what \
             it applies to"
        );
    }

    proptest::proptest! {
        /// No expression crashes or hangs the rewriting: shortcuts, powers,
        /// linear parts and brackets in any order.
        #[test]
        fn no_expression_crashes(
            expression in "(gaus|pol|expo|cheb1|landau|breitwigner|crystalball|bigaus|CONV|NSUM\\(|x|y|p|a|[0-9]|\\[|\\]|\\(|\\)|\\{|\\}|,|:|\\+|\\*|\\^|-|n| |@|\\.|e|\"|µ){0,24}",
            values in 0_usize..16,
        ) {
            match Function1::new("f", expression, 0.0, 1.0, vec![0.5; values]) {
                Ok(f) => {
                    proptest::prop_assert_eq!(f.par_names().len(), values);
                    let mut w = crate::core::buffer::WBuffer::with_origin(0);
                    let encoded = crate::streamer::Encoder::new(crate::streamer::builtin())
                        .top(&mut w, &f.to_dyn());
                    proptest::prop_assert!(encoded.is_ok(), "{encoded:?}");
                }
                Err(e) => proptest::prop_assert!(e.to_string().starts_with("the formula `")),
            }
        }
    }

    #[test]
    fn linear_parts_are_kept_as_root_keeps_them() {
        let f = Function1::new("l", "x++sin(x) ++ 1", 0.0, 1.0, vec![1.0, 2.0, 3.0]).expect("l");
        assert_eq!(f.formula(), "([p0]*(x))+([p1]*(sin(x)))+([p2]*(1))");
        assert_eq!(f.par_names(), ["p0", "p1", "p2"]);
        let formula = built(&f).expect("built");
        assert_eq!(formula.bits, 0x1_0400);
        let parts: Vec<(&str, &str, i32)> = formula
            .linear_parts
            .iter()
            .map(|(title, part)| (title.as_str(), part.text.as_str(), part.ndim))
            .collect();
        assert_eq!(
            parts,
            [("x", "x", 1), ("sin(x)", "sin(x)", 1), ("1", "1", 0)]
        );
        assert_eq!(
            refused("x++[0]*x", 2),
            "the formula `x++[0]*x` has linear parts (`++`) and parameters, in brackets or \
             from a shortcut: ROOT multiplies each part by a parameter of its own, numbered \
             from 0, so the parts cannot have their own: write the parts without parameters"
        );
        assert_eq!(
            refused("pol1++x", 3),
            "the formula `pol1++x` has linear parts (`++`) and parameters, in brackets or \
             from a shortcut: ROOT multiplies each part by a parameter of its own, numbered \
             from 0, so the parts cannot have their own: write the parts without parameters"
        );
        assert_eq!(
            refused("x++[01]", 2),
            "the formula `x++[01]` numbers a parameter `[01]` with a leading zero: write `[1]`"
        );
        assert_eq!(
            refused("x++x^2", 2),
            "the formula `x++x^2` has linear parts (`++`) and a power (`^` or `**`), which ROOT \
             6.42 cannot read together (it splits the power): write the power as a product, as \
             `x*x`"
        );
        assert_eq!(
            refused("x++", 2),
            "the formula `x++` has an empty linear part (`++` at an end, or twice): give each \
             part, as `x++x*x`"
        );
        assert_eq!(
            refused("x++x*x", 1),
            "the formula `x++x*x` has 2 parameters (p0, p1), got 1 value: give one value per \
             parameter, in this order"
        );
        // `x[0]` is the variable, not a parameter.
        let v = Function1::new("v", "x[0]++x[0]*x[0]", 0.0, 1.0, vec![1.0, 2.0]).expect("v");
        assert_eq!(v.par_names(), ["p0", "p1"]);
    }

    #[test]
    fn compositions_are_built_or_refused() {
        let conv = Function1::new("c", "CONV(expo, gaus)", -1.0, 1.0, vec![1.0, 2.0, 3.0, 4.0])
            .expect("conv");
        // The second `Constant` is dropped: the product's is the first's.
        assert_eq!(conv.par_names(), ["Constant", "Slope", "Mean", "Sigma"]);
        assert_eq!((conv.formula(), conv.title()), ("", "CONV(expo, gaus)"));
        let o = conv.to_dyn();
        let c = o
            .get("fComposition")
            .and_then(Value::as_object)
            .expect("composition");
        let second = c
            .get("fFunction2")
            .and_then(Value::as_object)
            .expect("second");
        assert_eq!(second.str("fName").ok(), Some("gaus"));
        assert_eq!(floats(second, "fParMin").ok(), Some(vec![1.0, 0.0, 0.0]));
        assert_eq!(floats(c, "fParams2").ok(), Some(vec![3.0, 4.0]));
        assert_eq!(c.f64("fXmin").ok(), Some(-1.2));
        // Without a `Constant` in the first, nothing is dropped.
        let kept = Function1::new("k", "CONV(pol1,landau)", -1.0, 1.0, vec![0.0; 5]).expect("k");
        assert_eq!(kept.par_names(), ["p0", "p1", "Constant", "MPV", "Sigma"]);
        let kept = Function1::new("k", "CONV(gaus,pol1)", -1.0, 1.0, vec![0.0; 5]).expect("k");
        assert_eq!(kept.par_names(), ["Constant", "Mean", "Sigma", "p0", "p1"]);
        let twice = Function1::new("t", "CONV(gaus,gaus)", -1.0, 1.0, vec![0.0; 5]).expect("t");
        assert_eq!(
            twice.par_names(),
            ["Constant", "Mean", "Sigma", "Mean", "Sigma"]
        );
        // New values reach both functions; the second's `Constant` stays 1.
        let mut changed = conv.clone();
        changed
            .set_parameters(vec![5.0, 6.0, 7.0, 8.0])
            .expect("values");
        let o = changed.to_dyn();
        let c = o
            .get("fComposition")
            .and_then(Value::as_object)
            .expect("composition");
        assert_eq!(floats(c, "fParams1").ok(), Some(vec![5.0, 6.0]));
        assert_eq!(floats(c, "fParams2").ok(), Some(vec![7.0, 8.0]));
        let back = Function1::from_dyn(&conv.to_dyn()).expect("back");
        assert_eq!(back.parameters(), [1.0, 2.0, 3.0, 4.0]);
        assert_eq!(back.par_names(), conv.par_names());
        assert_eq!(
            refused("CONV(gaus)", 3),
            "the formula `CONV(gaus)` passes `CONV` one function: give two, as `CONV(f,g)`"
        );
        assert_eq!(
            refused("CONV(a,b,c)", 0),
            "the formula `CONV(a,b,c)` passes `CONV` more than two functions: give two, as \
             `CONV(f,g)`"
        );
        assert_eq!(
            refused("CONV(,gaus)", 3),
            "the formula `CONV(,gaus)` passes `CONV` an empty function: give two, as \
             `CONV(f,g)`"
        );
        assert_eq!(
            refused("CONV(expo,gaus)", 3),
            "the formula `CONV(expo,gaus)` has 4 parameters (Constant, Slope, Mean, Sigma), \
             got 3 values: give one value per parameter, in this order"
        );
        for expression in ["2*CONV(expo,gaus)", "CONV(CONV(expo,gaus),gaus)"] {
            assert_eq!(
                refused(expression, 6),
                format!(
                    "the formula `{expression}` uses `CONV` inside an expression: ROOT reads \
                     `CONV(f,g)` only as the whole expression: make it the whole expression, \
                     or write the convolution out"
                )
            );
        }
        assert_eq!(
            refused("NSUM(expo,gaus)", 5),
            "the formula `NSUM(expo,gaus)` is a sum of functions normalized by ROOT (`NSUM`): \
             ROOT stores the integral of each term over the range, which only evaluating the \
             terms gives, and rhizoid does not evaluate formulas; write the sum as a formula, \
             each term divided by its integral"
        );
        assert_eq!(
            refused("[0]*NSUM(f,g)", 1),
            "the formula `[0]*NSUM(f,g)` uses `NSUM`, which rhizoid does not build (ROOT \
             stores the integral of each term): write the sum out, each term divided by its \
             integral"
        );
    }

    #[test]
    fn a_function_of_sampled_points_has_them_alone() {
        let s = Function1::sampled("s", vec![0.0, 0.25, 1.0, 2.25, 4.0], 0.0, 2.0).expect("s");
        assert_eq!((s.title(), s.formula(), s.npx()), ("s", "", 4));
        assert_eq!(s.saved(), [0.0, 0.25, 1.0, 2.25, 4.0, 0.0, 2.0]);
        assert_eq!(s.parameters(), [0.0; 0]);
        // Drawn with as many points as values, at least 4.
        assert_eq!(
            Function1::sampled("t", vec![1.0; 3], 0.0, 1.0)
                .map(|t| t.npx())
                .ok(),
            Some(4)
        );
        assert_eq!(
            Function1::sampled("t", vec![1.0; 51], 0.0, 1.0)
                .map(|t| t.npx())
                .ok(),
            Some(50)
        );
        assert_eq!(
            Function1::sampled("t", vec![1.0; 2], 0.0, 1.0)
                .map(|t| t.saved().len())
                .ok(),
            Some(4)
        );
        let e = Function1::sampled("t", vec![], 0.0, 1.0).expect_err("no value");
        assert_eq!(
            e.to_string(),
            "0 values to save from the function `t`: save at least two, at xmin and xmax"
        );
        let mut two = Function1::sampled("t", vec![1.0; 2], 0.0, 1.0).expect("two");
        assert_eq!(
            two.set_parameters(vec![1.0])
                .map_err(|e| e.to_string())
                .err()
                .as_deref(),
            Some("the function `t` has 0 parameters, got 1 value: give one per parameter")
        );
        let e = Function1::sampled("t", vec![1.0], 0.0, 1.0).expect_err("one value");
        assert_eq!(
            e.to_string(),
            "1 value to save from the function `t`: save at least two, at xmin and xmax"
        );
        let e = Function1::sampled("t", vec![1.0; 2], 1.0, 1.0).expect_err("empty");
        assert_eq!(
            e.to_string(),
            "the domain [1, 1] of the function `t`: give xmin below xmax, both finite"
        );
        let back = Function1::from_dyn(&s.to_dyn()).expect("back");
        assert_eq!(back.saved(), s.saved());
        assert_eq!(back.par_names(), [""; 0]);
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
        assert_eq!(
            message(f.set_npx(10_000_001).expect_err("too many")),
            "10000001 points to draw the function `line` with: give 4 to 10000000, what \
             `TF1::SetNpx` takes"
        );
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
        let file = crate::File::open(&path, crate::ReadOptions::new()).expect("open");
        let line = file.get::<Function1>("line").expect("line");
        (file, line)
    }

    /// Whether `f`, encoded, is the object of `key` in the ROOT-written
    /// `fixture`, byte for byte; else the first byte that differs.
    fn as_root_wrote(fixture: &str, key: &str, f: &Function1) -> core::result::Result<(), String> {
        use crate::core::buffer::{RBuffer, WBuffer};
        use crate::core::key::KeyHeader;
        use crate::streamer::Encoder;
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/data")
            .join(fixture);
        let bytes = std::fs::read(&path).expect("read");
        let file = crate::File::open(&path, crate::ReadOptions::new()).expect("open");
        let k = file.keys().find(|k| k.name() == key).expect("key");
        let at = usize::try_from(k.offset().get()).expect("small");
        let header =
            KeyHeader::decode(&mut RBuffer::new(&bytes[at..], 0).at(k.offset())).expect("key");
        let raw = file.root().read_raw(&format!("{key};1")).expect("raw");
        let mut w = WBuffer::with_origin(u32::from(header.key_len));
        Encoder::new(crate::streamer::builtin())
            .top(&mut w, &f.to_dyn())
            .map_err(|e| e.to_string())?;
        let ours = w.into_inner();
        if ours.len() != raw.len() {
            return Err(format!("{} bytes, ROOT {}", ours.len(), raw.len()));
        }
        // But for a `bool` ROOT stored as a byte other than 0 or 1, read
        // as true (`TFormula::fAllParametersSetted`, uninitialized there).
        match ours
            .iter()
            .zip(&raw)
            .position(|(a, b)| !(a == b || (*a == 1 && *b > 1)))
        {
            None => Ok(()),
            Some(i) => Err(format!("byte {i}: {}, ROOT {}", ours[i], raw[i])),
        }
    }

    /// The function of the ROOT-written fixture, built: ROOT's bytes.
    #[test]
    fn a_built_function_is_written_as_root_writes_it() {
        let mut line =
            Function1::new("line", "[0]*x+[1]", -1.0, 7.0, vec![1.5, -0.25]).expect("line");
        line.set_par_errors(vec![0.1, 0.0]).expect("errors");
        assert_eq!(as_root_wrote("root_hists.root", "line", &line), Ok(()));
    }

    /// Every function of `root_function_kinds.root` (ROOT's shortcuts,
    /// linear parts, a convolution, sampled points), built from its
    /// expression and values: ROOT's bytes.
    #[test]
    fn functions_of_every_kind_are_written_as_root_writes_them() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/data/root_function_kinds.root");
        let file = crate::File::open(&path, crate::ReadOptions::new()).expect("open");
        let mut differ = Vec::new();
        let mut seen = 0;
        for key in file.keys() {
            let name = key.name().to_owned();
            let theirs: Function1 = file.get(&name).expect("function");
            let ours = if name == "sampled" {
                let saved = theirs.saved();
                Function1::sampled("sampled", saved[..saved.len() - 2].to_vec(), 0.0, 2.0)
            } else {
                // Parameters 0.5, 1.5, …
                let values = (0..theirs.parameters().len())
                    .map(|i| 0.5 + f64::from(u32::try_from(i).expect("few")))
                    .collect();
                Function1::new(&name, theirs.title(), -1.0, 1.0, values)
            };
            let ours = ours.expect(&name);
            assert_eq!(ours.par_names(), theirs.par_names(), "{name}");
            if let Err(e) = as_root_wrote("root_function_kinds.root", &name, &ours) {
                differ.push(format!("{name} ({}): {e}", theirs.title()));
            }
            seen += 1;
        }
        assert_eq!(seen, 47);
        assert!(differ.is_empty(), "{}", differ.join("\n"));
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
