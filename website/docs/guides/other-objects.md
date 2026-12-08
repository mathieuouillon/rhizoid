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
use rhizoid_io::File;
use rhizoid_io::objects::{Axis, ErrorMode, Profile1};

// Σw·y and the entries of each cell, under- and overflow included.
let mut p = Profile1::new("p", "response", Axis::uniform(2, 0.0, 2.0)?)
    .with_values_flow(vec![0.0, 10.0, 24.0, 0.0])?
    .with_sumw2(vec![0.0, 52.0, 200.0, 0.0])?;
p.set_bin_entries(vec![0.0, 2.0, 3.0, 0.0])?;
p.set_error_mode(ErrorMode::Spread);

rhizoid_io::create("profile.root", |f| f.put("p", &p))?;

let p: Profile1 = File::open("profile.root")?.get("p")?;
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

## Graphs

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::File;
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

rhizoid_io::create("graphs.root", |f| {
    f.put("g", &g)?;
    f.put("ge", &ge)?;
    f.put("ga", &ga)
})?;

let file = File::open("graphs.root")?;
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
use rhizoid_io::File;
use rhizoid_io::objects::{Function1, Hist1};

let file = File::open("hists.root")?;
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

rhizoid_io::create("copy.root", |f| f.put("line", &line))?;
assert_eq!(File::open("copy.root")?.get::<Function1>("line")?.formula(), line.formula());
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
use rhizoid_io::File;
use rhizoid_io::objects::Function1;

// `norm` before `tau`: named parameters in alphabetical order.
let mut decay = Function1::new("decay", "[norm]*exp(-x/[tau])", 0.0, 5.0, vec![2.0, 1.5])?;
assert_eq!(decay.par_names(), ["norm", "tau"]);
decay.set_par_errors(vec![0.25, 0.125])?;
decay.set_par_limits(vec![0.0, 0.5], vec![10.0, 3.0])?;
decay.set_fit(12.5, 9);
decay.set_npx(200)?;
rhizoid_io::create("decay.root", |f| f.put("decay", &decay))?;
// In ROOT: `decay->Eval(1.5)` is 2·e⁻¹.

assert_eq!(File::open("decay.root")?.get::<Function1>("decay")?.parameters(), [2.0, 1.5]);

// What ROOT would refuse, or what rhizoid cannot check, is refused.
assert!(Function1::new("bad", "[0]*x+[1]", 0.0, 1.0, vec![1.0]).is_err()); // two parameters
assert!(Function1::new("bad", "gaus", 0.0, 1.0, vec![1.0, 0.0, 1.0]).is_err()); // write it out
assert!(Function1::new("bad", "x", 1.0, 0.0, vec![]).is_err()); // xmin not below xmax
# std::env::set_current_dir(std::env::temp_dir())?;
# std::fs::remove_dir_all(&dir).ok();
# Ok::<(), Box<dyn std::error::Error>>(())
```

rhizoid checks what it can without parsing the expression, and refuses, saying
why:

- an empty expression;
- values that are not one per parameter;
- a domain whose `xmin` is not below `xmax`, or not finite;
- a variable other than x (`y`, `z`, `t`, `x[1]`): a `TF1` has one;
- ROOT's shortcuts that bring parameters of their own (`gaus`, `expo`,
  `landau`, `crystalball`, `breitwigner`, `pol`, `cheb`, also inside a longer
  name such as `polar`, where ROOT replaces them too; `CONV`, `NSUM`): write
  them out with their parameters in brackets, as `TFormula::GetExpFormula`
  shows them;
- ranges of parameters (`[0..2]`), linear parts (`++`), lambda expressions
  (`[](double *x, double *p) {…}`), parameter names with `**` or `--` (which
  ROOT rewrites), and numbered parameters with a leading zero (`[01]`).

An expression that is not valid C++, or calls a function ROOT does not know,
is an error in ROOT, when ROOT reads the function.

`formula()` is the expression as stored: without spaces, numbered parameters
named (`[p0]*x+[p1]`). ROOT rewrites some of it further (`x^2` is
`TMath::Sq(x)`). The title is the expression as given, until `set_title`.

`set_saved(values, xmin, xmax)` saves values from the function (`fSave`), as
`TF1::Save` saves them: `values` at evenly spaced x from `xmin` to `xmax`.
`saved()` gives them as stored, with `xmin` and `xmax` at the end. ROOT draws and evaluates a function defined in
C++ code from them; a formula, from its formula. You give them: rhizoid does
not compute them.

## Strings and names

```rust
# let dir = std::env::temp_dir().join(format!("rhizoid-site-{}", std::process::id()));
# std::fs::create_dir_all(&dir)?;
# std::env::set_current_dir(&dir)?;
use rhizoid_io::File;
use rhizoid_io::objects::{Named, StringObject};

rhizoid_io::create("strings.root", |f| {
    f.put("version", &StringObject::new("2026-11-29"))?;
    f.put("config", &Named::new("config", r#"{"threshold": 12.5}"#))
})?;

let file = File::open("strings.root")?;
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
