---
sidebar_position: 3
---

# Profiles, graphs, functions and strings

Each is a data model in `rhizoid_io::objects`, read with `file.get` and written
with `put`.

## Profiles

`Profile1`, `Profile2` and `Profile3` are `TProfile`, `TProfile2D` and
`TProfile3D`: per cell, sums of a value.

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::{File, FileWriter, ReadOptions, WriteOptions};
use rhizoid_io::objects::{Axis, ErrorMode, Profile1};

// Σw·y and the entries of each cell, under- and overflow included.
let mut p = Profile1::new("p", "response", Axis::uniform(2, 0.0, 2.0)?)
    .with_values_flow(vec![0.0, 10.0, 24.0, 0.0])?
    .with_sumw2(vec![0.0, 52.0, 200.0, 0.0])?
    .with_entries(5.0);
p.set_bin_entries(vec![0.0, 2.0, 3.0, 0.0])?;
p.set_error_mode(ErrorMode::Spread);

let f = FileWriter::create("profile.root", WriteOptions::new())?;
f.put("p", &p)?;
f.finish()?;

let p: Profile1 = File::open("profile.root", ReadOptions::new())?.get("p")?;
let means: Vec<f64> = p
    .values_flow()
    .iter()
    .zip(p.bin_entries())
    .map(|(sum, n)| if *n == 0.0 { 0.0 } else { sum / n })
    .collect();
assert_eq!(means, [0.0, 5.0, 8.0, 0.0]);
assert_eq!(p.error_mode().option(), "s");
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

| Method | ROOT member | Meaning |
|---|---|---|
| `values_flow()` | `fArray` | Σw·y per cell |
| `sumw2()` | `fSumw2` | Σw·y² per cell |
| `bin_entries()` | `fBinEntries` | Σw per cell |
| `bin_sumw2()` | `fBinSumw2` | Σw² per cell, when weighted |
| `error_mode()` | `fErrorMode` | how ROOT computes the error |
| `value_range()` | `fYmin`, `fYmax` | accepted values |
| `value_sums()` | `fTsumwy`, `fTsumwy2` | overall sums of the value |

Always give a profile its sums of squares, with `with_sumw2`: a new one stores none,
and ROOT 6.42 crashes on a profile without them (in `GetMean()`, `GetBinError()` and
`Clone()`).

## Graphs

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::{File, FileWriter, ReadOptions, WriteOptions};
use rhizoid_io::objects::{Graph, GraphAsymErrors, GraphErrors};

let g = Graph::new("g", "calibration", vec![0.0, 1.0, 2.0], vec![1.0, 3.0, 2.0])?;
let ge = GraphErrors::new(
    "ge", "with errors",
    vec![0.0, 1.0], vec![1.0, 3.0],     // x, y
    vec![0.5, 0.5], vec![0.1, 0.2],     // their errors
)?;
let ga = GraphAsymErrors::new(
    "ga", "asymmetric",
    vec![0.0, 1.0], vec![1.0, 3.0],
    [vec![0.1; 2], vec![0.2; 2], vec![0.3; 2], vec![0.4; 2]],   // x low, x high, y low, y high
)?;

let f = FileWriter::create("graphs.root", WriteOptions::new())?;
f.put("g", &g)?;
f.put("ge", &ge)?;
f.put("ga", &ga)?;
f.finish()?;

let file = File::open("graphs.root", ReadOptions::new())?;
let g: Graph = file.get("g")?;
for (x, y) in g.x().iter().zip(g.y()) {
    println!("{x} {y}");
}
assert_eq!(file.get::<GraphErrors>("ge")?.ey(), [0.1, 0.2]);
assert_eq!(file.get::<GraphAsymErrors>("ga")?.ey_high(), [0.4, 0.4]);

// Arrays of different lengths are refused when the graph is built.
assert!(Graph::new("bad", "", vec![0.0], vec![]).is_err());
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

## Functions

`Function1` is a `TF1` as data: its formula, parameters with their errors,
limits and names, its domain, the number of points it is drawn with, values
saved from it, and the result of the fit that set the parameters. rhizoid reads,
builds and writes it, and never evaluates it.

A function read is written back with what the model does not expose (line
colours, a function defined in C++ code) unchanged.

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
# std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/root_hists.root"), "hists.root")?;
use rhizoid_io::{File, FileWriter, ReadOptions, WriteOptions};
use rhizoid_io::objects::{Function1, Hist1};

let file = File::open("hists.root", ReadOptions::new())?;
let line: Function1 = file.get("line")?;
println!("{}: {}", line.name(), line.formula());
for (name, value) in line.par_names().iter().zip(line.parameters()) {
    println!("  {name} = {value}");
}
let (low, high) = line.domain();
assert!(low < high);

// The functions fitted to a histogram are stored inside it.
let h: Hist1<f64> = file.get("h1d")?;
for f in h.functions() {
    println!("{} chi2/ndf = {}/{}", f.name(), f.chisquare(), f.ndf());
}

let f = FileWriter::create("copy.root", WriteOptions::new())?;
f.put("line", &line)?;
f.finish()?;
assert_eq!(File::open("copy.root", ReadOptions::new())?.get::<Function1>("line")?.formula(), line.formula());
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

### A function from a formula

`Function1::new` builds the `TF1` that `TF1(name, expression, xmin, xmax)`
then `SetParameters` make. The expression is in ROOT's syntax, with
parameters in brackets: numbered, `[0]`, `[1]` (named `p0`, `p1`; `[2]` alone
makes three, as in ROOT), or named, `[tau]`. The values come in ROOT's order of
the parameters, which `par_names` gives: numbered ones by number, then named
ones in alphabetical order.

ROOT compiles the expression when it reads the function, as it does for its
own, and evaluates it from there. rhizoid does neither: what only evaluating
the formula gives (values saved from it), the result of a fit (errors of the
parameters, χ², degrees of freedom) and the limits a fit uses are written only
if you set them.

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::{File, FileWriter, ReadOptions, WriteOptions};
use rhizoid_io::objects::Function1;

// `norm` before `tau`: named parameters in alphabetical order.
let mut decay = Function1::new("decay", "[norm]*exp(-x/[tau])", 0.0, 5.0, vec![2.0, 1.5])?;
assert_eq!(decay.par_names(), ["norm", "tau"]);
decay.set_par_errors(vec![0.25, 0.125])?;
decay.set_par_limits(vec![0.0, 0.5], vec![10.0, 3.0])?;
decay.set_fit(12.5, 9);
decay.set_npx(200)?;
let f = FileWriter::create("decay.root", WriteOptions::new())?;
f.put("decay", &decay)?;
f.finish()?;
// In ROOT: `decay->Eval(1.5)` is 2·e⁻¹.

assert_eq!(File::open("decay.root", ReadOptions::new())?.get::<Function1>("decay")?.parameters(), [2.0, 1.5]);

// What ROOT would refuse, or what rhizoid cannot check, is refused.
assert!(Function1::new("bad", "[0]*x+[1]", 0.0, 1.0, vec![1.0]).is_err()); // two parameters
assert!(Function1::new("bad", "x", 1.0, 0.0, vec![]).is_err()); // xmin not below xmax
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

ROOT's shortcuts are expanded as ROOT 6.42 expands them, with the parameters
they add, so that the file holds what ROOT writes for the same expression:
`gaus`, `expo`, `landau`, `crystalball`, `breitwigner`, `cheb0` to `cheb10`,
`polN`; normalized with an `n` (`gausn`, `landaun`, `crystalballn`); the number
of their first parameter in parentheses (`gaus(0)+expo(3)`); as `xgaus`,
`xpol2` or `gaus[x]`; with x as each of its variables (`gaus[x,x]`,
`bigaus[x,x]`). A shortcut alone names its parameters as ROOT does
(`gaus`: `Constant`, `Mean`, `Sigma`; `expo`: `Constant`, `Slope`; `gaus[x,x]`:
`Constant`, `MeanX`, `SigmaX`, `MeanY`, `SigmaY`, and `bigaus[x,x]` `Rho` too);
in a sum they are numbered, and `expo[x,x]` and `landau[x,x]` are numbered
alone too. Linear parts, `1 ++ x ++ x*x`, are kept as ROOT keeps them
for linear fits: the sum of the parts, each multiplied by a parameter, and each
part a formula of its own. `CONV(f,g)` is the convolution of two functions,
each an expression (`CONV(expo, gaus)`), with the parameters of both (the
second's `Constant` dropped when both have one); ROOT computes it when it
evaluates it.

```rust
use rhizoid_io::objects::Function1;

let peak = Function1::new("peak", "gaus(0) + pol1(3)", -2.0, 2.0, vec![2.0, 0.5, 0.75, 1.0, -0.25])?;
assert_eq!(peak.par_names(), ["p0", "p1", "p2", "p3", "p4"]);
assert_eq!(
    peak.formula(),
    "[p0]*exp(-0.5*((x-[p1])/[p2])*((x-[p1])/[p2]))+([p3]+[p4]*x)"
);
let fit = Function1::new("fit", "1 ++ x ++ x*x", -1.0, 3.0, vec![0.5, -1.0, 2.0])?;
assert_eq!(fit.formula(), "([p0]*(1))+([p1]*(x))+([p2]*(x*x))");
let smeared = Function1::new("smeared", "CONV(expo, gaus)", 0.0, 5.0, vec![1.0, -0.5, 0.0, 0.25])?;
assert_eq!(smeared.par_names(), ["Constant", "Slope", "Mean", "Sigma"]);
# Ok::<(), rhizoid_io::Error>(())
```

rhizoid rewrites the expression as ROOT does, without compiling it, and
refuses, saying why:

- an empty expression, or `{}` (which ROOT takes as no formula);
- brackets that do not match (`gaus)`, `(x`, `{(x})`), counted in strings
  too as ROOT counts them: ROOT 6.42 crashes on a bracket that closes
  nothing, when it builds the function and when it reads it; and `++` inside
  brackets (`sin(x++1)`), as ROOT splits the expression at each `++`;
- an operator without a value where it needs one (`x+`, `*x`, `x+*2`,
  `2^^^3`, `x!`), an empty argument (`max(x,)`) or empty parentheses
  (`x*()`): C++ does not compile them, and ROOT rewrites `2^^^3` into
  `pow(2,pow(pow(,,3)))`;
- a power that starts with `!`, with two signs, or with a sign and `(`
  (`x^!x`, `x^--x`, `x^-(x+1)`): ROOT 6.42 ends the power too early, and
  makes `pow(x,)!x`, `pow(x,-)-x` and `pow(x,-(x)+1)` of them. Write the
  whole power in parentheses, `x^(-(x+1))`;
- braces anywhere but around the whole expression (`{x}+1`,
  `std::max({x,1.0})`), or a comma in those (`{x,1}`): ROOT compiles the
  braces as C++ when it builds the function, and stores the formula without
  them, so that it reads another formula from the file;
- a power beside a comma or the `:` of `?:` (`max(x^2,3)`, `c?1:x^2`): ROOT
  6.42 does not end the power there, and makes `max(pow(x,2,3))` of it. With
  the power in parentheses, `max((x^2),3)`, ROOT reads it, and so does
  rhizoid;
- values that are not one per parameter;
- a domain whose `xmin` is not below `xmax`, or not finite;
- a variable other than x (`y`, `z`, `t`, `x[1]`, `xygaus`): a `TF1` has one;
- a shortcut ROOT would turn into a different function, or leave as it is: inside a longer name where ROOT still replaces it (`polar`, `mygaus`),
  `pol1` next to `pol10` (ROOT replaces `pol1` in both), with arguments
  (`gaus(x,[0],[1],[2])`, `pol2(x,0)`), a normalized form ROOT does not have
  or cannot compile (`expon`, `breitwignern`), `cheb11` and beyond, next to
  `++`, or after a parameter whose name has a shortcut's in it (`[pole]`);
- a shortcut alone numbered from other than 0 (`gaus(2)`): ROOT names its
  parameters as if it were, and complains when it reads it;
- linear parts with parameters of their own (`x ++ [0]*x`) or a power
  (`x ++ x^2`, which ROOT 6.42 splits);
- `NSUM(…)`: ROOT stores the integral of each term over the range, which only
  evaluating the terms gives; write the sum as a formula;
- `CONV` or `NSUM` inside a longer expression (`2*CONV(f,g)`): ROOT reads
  `CONV` only as the whole expression; `CONV` with other than two functions;
- ranges of parameters (`[0..2]`), lambda expressions
  (`[](double *x, double *p) {…}`), parameter names with `**`, `--`, `++` or `^`
  or `@` (which ROOT rewrites), and numbered parameters with a leading zero
  (`[01]`).

An expression rhizoid takes that is still not valid C++ (`x+"a"`), or calls a
function ROOT does not know, is an error in ROOT, when ROOT reads the function.

`formula()` is the expression as ROOT stores it: without spaces, shortcuts
expanded, numbered parameters named (`[p0]*x+[p1]`), powers as functions
(`x^2` is `TMath::Sq(x)`, `x^3` is `pow(x,3)`). It is empty for a convolution
and for sampled points; the title keeps the expression as given, until
`set_title`.

`set_saved(values, xmin, xmax)` saves values from the function (`fSave`), as
`TF1::Save` saves them: `values` at evenly spaced x from `xmin` to `xmax`.
`saved()` gives them as stored, with `xmin` and `xmax` at the end. ROOT draws
and evaluates a function defined in C++ code, or of sampled points, from them;
a formula, from its formula. You give them: rhizoid does not compute them.

### A function of sampled points

`Function1::sampled(name, values, xmin, xmax)` is a function of values alone,
at evenly spaced x from `xmin` to `xmax`: what ROOT writes for a function
defined in C++ code, without the code. ROOT draws and evaluates it from them,
interpolating linearly between two points, and gives 0 outside the range. It
has no formula and no parameters. Its `npx` is one less than the number of
values, at least 4 and at most 10 000 000; ROOT evaluates it from the values
whatever `npx` is.

```rust
use rhizoid_io::objects::Function1;

// In ROOT: `response->Eval(0.5)` is 2, between the first two values.
let response = Function1::sampled("response", vec![1.0, 3.0, 2.0], 0.0, 2.0)?;
assert_eq!(response.saved(), [1.0, 3.0, 2.0, 0.0, 2.0]);
# Ok::<(), rhizoid_io::Error>(())
```

A function defined in C++ code (`TF1("f", myfunction, 0, 1, 2)`) cannot be
built: ROOT needs the code to evaluate it, and a file holds only its
parameters and the values saved from it. Read from a file, it is written back
as it was, with the parameters and saved values set on it.

## Strings and names

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::{File, FileWriter, ReadOptions, WriteOptions};
use rhizoid_io::objects::{Named, StringObject};

let f = FileWriter::create("strings.root", WriteOptions::new())?;
f.put("version", &StringObject::new("2026-11-29"))?;
f.put("config", &Named::new("config", r#"{"threshold": 12.5}"#))?;
f.finish()?;

let file = File::open("strings.root", ReadOptions::new())?;
assert_eq!(file.get::<StringObject>("version")?.as_str(), "2026-11-29");
assert_eq!(file.get::<Named>("config")?.title(), r#"{"threshold": 12.5}"#);
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

`Named` (`TNamed`) is the usual way to keep a short text with a name; a JSON
configuration in its title is a common habit. `Object` (`TObject`) exists as a
base class for [your own classes](user-classes.md).

## Everything else

A class without a model here still reads, and is often written back, as a
[dynamic object](dynamic-objects.md).
