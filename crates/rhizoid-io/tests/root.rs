//! The object models against ROOT itself: ROOT reads the objects we build
//! as we do, we read what ROOT writes as ROOT does, and ROOT reads its own
//! objects after we rewrite them, unchanged (fitted functions included).
//! ROOT must not warn or complain while reading. Every class modeled:
//! `TH1`/`TH2`/`TH3` in each cell type, profiles, graphs, `TF1`, `TNamed`,
//! `TObjString`.
//!
//! Without ROOT, the ROOT-written fixture (`tests/data/root_hists.root`) is
//! still compared with what ROOT read from it (`root_hists.txt`, made by
//! `tools/root-fixture.sh`). With `RHIZOID_ROOT` naming a `root`
//! executable, every direction runs against that ROOT.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use rhizoid_io::objects::{
    Axis, Cell, ErrorMode, Function1, Graph, GraphAsymErrors, GraphErrors, Hist1, Hist2, Hist3,
    HistStats, Named, Profile1, Profile2, Profile3, StringObject,
};
use rhizoid_io::{File, FileWriter, ReadOptions, WriteOptions};

fn data(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name)
}

fn macro_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/cross")
        .join(name)
}

/// A fact: text, floats compared exactly, or an axis's edges as
/// `GetBinLowEdge` computes them.
#[derive(Clone, Debug)]
enum Fact {
    Text(String),
    Floats(Vec<f64>),
    /// Uniform edges are computed, `xmin + i·width`. ROOT builds that fuse
    /// that into one rounding (arm64 builds: `fmadd` in
    /// `TAxis::GetBinLowEdge`) give edges that differ from those of builds
    /// that round twice (x86-64 ones without FMA, which made the fixture,
    /// and rhizoid's `Axis::edges`) by up to ε/2·(|i·w| + 2L), where L is
    /// the axis's largest edge and |i·w| ≤ 2L: 2.2e-16 where the other
    /// gives 0. So against a live ROOT, edges agree within 4 ε·L, twice
    /// that. What the axis stores (`binning`: `fNbins`, `fXmin`, `fXmax`,
    /// `fXbins`) is compared exactly, and so are edges where no live ROOT
    /// computed them ([`exact`]).
    Edges(Vec<f64>),
}

impl PartialEq for Fact {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Text(a), Self::Text(b)) => a == b,
            (Self::Floats(a), Self::Floats(b)) => a == b,
            (Self::Edges(a), Self::Edges(b)) => {
                let largest = a
                    .iter()
                    .chain(b)
                    .filter(|x| x.is_finite())
                    .fold(0.0_f64, |m, x| m.max(x.abs()));
                let tolerance = 4.0 * f64::EPSILON * largest;
                a.len() == b.len()
                    && a.iter().zip(b).all(|(x, y)| {
                        x == y || (x.is_finite() && y.is_finite() && (x - y).abs() <= tolerance)
                    })
            }
            _ => false,
        }
    }
}

/// `(key, field)` → fact.
type Dump = BTreeMap<(String, String), Fact>;

const TEXT_FIELDS: [&str; 11] = [
    "class",
    "name",
    "title",
    "string",
    "axistitle0",
    "axistitle1",
    "axistitle2",
    "functions",
    "errormode",
    "parnames",
    "formula",
];

/// Parses `KEY FIELD VALUE...` lines (from `root_dump.C`).
fn parse(text: &str) -> Dump {
    let mut out = Dump::new();
    for line in text.lines() {
        if line.starts_with("Processing") || line.trim().is_empty() {
            continue;
        }
        let mut parts = line.splitn(3, ' ');
        let (Some(key), Some(field)) = (parts.next(), parts.next()) else {
            continue;
        };
        let rest = parts.next().unwrap_or_default();
        let floats = || -> Vec<f64> {
            rest.split_whitespace()
                .map(|x| x.parse().expect("a float"))
                .collect()
        };
        let fact = if TEXT_FIELDS.contains(&field) || key == "FILE" {
            Fact::Text(rest.to_owned())
        } else if field.starts_with("edges") {
            Fact::Edges(floats())
        } else {
            Fact::Floats(floats())
        };
        out.insert((key.to_owned(), field.to_owned()), fact);
    }
    out
}

fn run_root(root: &str, script: &str, file: &Path) -> std::process::Output {
    std::process::Command::new(root)
        .args(["-b", "-q", "-l"])
        .arg(format!(
            "{}(\"{}\")",
            macro_path(script).display(),
            file.display()
        ))
        .output()
        .expect("run root")
}

/// What ROOT reads from `file`, checking it said nothing while reading.
fn root_dump(root: &str, file: &Path) -> Dump {
    let out = run_root(root, "root_dump.C", file);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "ROOT failed on {}: {stderr}",
        file.display()
    );
    for line in stdout.lines().chain(stderr.lines()) {
        assert!(
            !(line.contains("Error in <") || line.contains("Warning in <")),
            "ROOT complained reading {}: {line}",
            file.display()
        );
    }
    let dump = parse(&stdout);
    assert_eq!(
        dump.get(&("FILE".to_owned(), "recovered".to_owned())),
        Some(&Fact::Text("0".to_owned())),
        "ROOT had to recover {}",
        file.display()
    );
    dump
}

fn root() -> Option<String> {
    std::env::var("RHIZOID_ROOT").ok()
}

/// The 64-bit histograms (`TH1L`, `TH2L`, `TH3L`) exist from ROOT 6.32 on:
/// an older ROOT has no such class and cannot read them.
fn has_long_histograms(root: &str) -> bool {
    root_version(root) >= 6_32_00
}

/// This ROOT's version, as `gROOT->GetVersionInt()` gives it (`6_42_00`).
fn root_version(root: &str) -> u32 {
    let out = std::process::Command::new(root)
        .args(["-b", "-q", "-l", "-e"])
        .arg(r#"printf("ROOTVERSION %d\n", gROOT->GetVersionInt());"#)
        .output()
        .expect("run root");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .find_map(|l| l.strip_prefix("ROOTVERSION ")?.trim().parse().ok())
        .expect("ROOT's version")
}

/// A job killed after `AutoSave("SaveSelf")` leaves a file that opens
/// without recovery and holds what was saved: its check says that it was
/// not closed, whether the job made the file or updated it.
#[test]
fn a_file_root_saved_but_did_not_close_fails_its_check() {
    let Some(root) = root() else { return };
    let dir = std::env::temp_dir().join(format!("rhizoid-save-self-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("dir");
    let (new, updated) = (dir.join("new.root"), dir.join("updated.root"));
    FileWriter::create(&updated, WriteOptions::new())
        .expect("create")
        .finish()
        .expect("finish");
    for path in [new, updated] {
        let out = run_root(&root, "root_save_self.C", &path);
        assert!(out.status.success(), "{out:?}");
        let file = File::open(&path, ReadOptions::new()).expect("open");
        assert_eq!(file.diagnostics(), [], "{}", path.display());
        assert_eq!(file.tree("t").expect("tree").len(), 10_000);
        let report = file.check().expect("check");
        assert_eq!(report.errors.len(), 1, "{report:?}");
        assert!(
            report.errors[0].1.starts_with("the file was not closed"),
            "{report:?}"
        );
        assert_eq!(report.stopped, None);
    }
    std::fs::remove_dir_all(&dir).ok();
}

const LONG_HISTOGRAMS: [&str; 3] = ["TH1L", "TH2L", "TH3L"];

/// Whether this ROOT computes Fourier transforms (`TVirtualFFT`, built
/// with FFTW), which a convolution (`CONV`, `TF1Convolution`) evaluates
/// with: ROOT 6.30's Docker image, which the nightly runs, is built without
/// FFTW.
#[expect(clippy::panic, reason = "a test's message")]
fn has_fft(root: &str) -> bool {
    let out = std::process::Command::new(root)
        .args(["-b", "-q", "-l", "-e"])
        .arg(r#"Int_t n = 8; printf("ROOTFFT %d\n", TVirtualFFT::FFT(1, &n, "R2C ES K") != 0);"#)
        .output()
        .expect("run root");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let answer = stdout.lines().find_map(|l| l.strip_prefix("ROOTFFT "));
    let Some(answer) = answer else {
        panic!(
            "ROOT did not say whether it has a Fourier transform: {}",
            String::from_utf8_lossy(&out.stderr)
        )
    };
    answer.trim() == "1"
}

/// What ROOT without a Fourier transform says evaluating a convolution
/// (`TF1Convolution::MakeFFTConv`, 6.30 to 6.42), before it falls back to
/// a numerical one.
const NO_FFT: [&str; 2] = [
    "Error in <TVirtualFFT::FFT>: handler not found",
    "Warning in <TF1Convolution::MakeFFTConv>: Cannot use FFT, probably FFTW package is not \
     available. Switch to numerical convolution",
];

fn text(s: &str) -> Fact {
    Fact::Text(s.to_owned())
}

fn nums(v: &[f64]) -> Fact {
    Fact::Floats(v.to_vec())
}

/// `GetStats`'s order: Σw, Σw², Σwx, Σwx², then y, then z.
fn stats(s: &HistStats, dim: usize) -> Vec<f64> {
    let mut v = vec![s.tsumw, s.tsumw2, s.tsumwx, s.tsumwx2];
    if dim >= 2 {
        v.extend([s.tsumwy, s.tsumwy2, s.tsumwxy]);
    }
    if dim >= 3 {
        v.extend([s.tsumwz, s.tsumwz2, s.tsumwxz, s.tsumwyz]);
    }
    v
}

/// A sink for facts about one key.
struct Facts<'a>(&'a mut Dump, &'a str);

impl Facts<'_> {
    fn put(&mut self, field: &str, fact: Fact) {
        self.0.insert((self.1.to_owned(), field.to_owned()), fact);
    }

    fn axes(&mut self, axes: &[&Axis]) {
        for (i, a) in axes.iter().enumerate() {
            let mut binning = vec![f64::from(a.nbins()), a.min(), a.max()];
            if a.is_variable() {
                binning.extend(a.edges());
            }
            self.put(&format!("binning{i}"), Fact::Floats(binning));
            self.put(&format!("edges{i}"), Fact::Edges(a.edges()));
            self.put(&format!("axistitle{i}"), text(a.title()));
        }
    }

    fn functions(&mut self, fs: &[Function1]) {
        let names: Vec<String> = fs.iter().map(|f| format!("TF1:{}", f.name())).collect();
        self.put("functions", Fact::Text(names.join(" ")));
    }
}

macro_rules! hist_facts {
    ($f:expr, $h:expr, $dim:expr, $s:expr, [$($axis:ident),*]) => {{
        let h = $h;
        $f.put("name", text(h.name()));
        $f.put("title", text(h.title()));
        $f.put("values", Fact::Floats(h.values_flow().iter().map(|v| v.to_f64()).collect()));
        $f.put("sumw2", nums(h.sumw2()));
        $f.put("fEntries", Fact::Floats(vec![h.entries()]));
        $f.put("stats", Fact::Floats($s));
        $f.axes(&[$(h.$axis()),*]);
        $f.functions(&h.functions());
    }};
}

macro_rules! profile_facts {
    ($f:expr, $h:expr, $dim:expr, [$($axis:ident),*]) => {{
        let h = $h;
        let mut s = stats(h.stats(), $dim);
        let (sum, sum2) = h.value_sums();
        s.extend([sum, sum2]);
        hist_facts!($f, h, $dim, s, [$($axis),*]);
        $f.put("binentries", nums(h.bin_entries()));
        $f.put("binsumw2", nums(h.bin_sumw2()));
        $f.put("errormode", text(h.error_mode().option()));
        let (lo, hi) = h.value_range();
        $f.put("range", Fact::Floats(vec![lo, hi]));
    }};
}

fn hist1<T: Cell>(f: &mut Facts<'_>, file: &File, key: &str) {
    let h: Hist1<T> = file.get(key).expect("read");
    hist_facts!(f, &h, 1, stats(h.stats(), 1), [x_axis]);
}

fn hist2<T: Cell>(f: &mut Facts<'_>, file: &File, key: &str) {
    let h: Hist2<T> = file.get(key).expect("read");
    hist_facts!(f, &h, 2, stats(h.stats(), 2), [x_axis, y_axis]);
}

fn hist3<T: Cell>(f: &mut Facts<'_>, file: &File, key: &str) {
    let h: Hist3<T> = file.get(key).expect("read");
    hist_facts!(f, &h, 3, stats(h.stats(), 3), [x_axis, y_axis, z_axis]);
}

fn graph_points(
    f: &mut Facts<'_>,
    name: &str,
    title: &str,
    x: &[f64],
    y: &[f64],
    range: (f64, f64),
) {
    f.put("name", text(name));
    f.put("title", text(title));
    f.put("x", nums(x));
    f.put("y", nums(y));
    f.put("range", Fact::Floats(vec![range.0, range.1]));
}

/// `dump` with edges compared exactly: for the fixture, made by a ROOT
/// that rounds twice as rhizoid does, against rhizoid.
fn exact(dump: Dump) -> Dump {
    dump.into_iter()
        .map(|(k, fact)| match fact {
            Fact::Edges(v) => (k, Fact::Floats(v)),
            other => (k, other),
        })
        .collect()
}

/// What we read from `file`, in `root_dump.C`'s terms.
fn our_dump(file: &File) -> Dump {
    let mut out = Dump::new();
    let keys: Vec<(String, String)> = file
        .keys()
        .map(|k| {
            (
                format!("{};{}", k.name(), k.cycle()),
                k.class_name().to_owned(),
            )
        })
        .collect();
    for (key, class) in keys {
        let mut f = Facts(&mut out, &key);
        f.put("class", text(&class));
        match class.as_str() {
            "TObjString" => {
                let s: StringObject = file.get(&key).expect("read");
                f.put("string", text(s.as_str()));
            }
            "TNamed" => {
                let n: Named = file.get(&key).expect("read");
                f.put("name", text(n.name()));
                f.put("title", text(n.title()));
            }
            "TH1C" => hist1::<i8>(&mut f, file, &key),
            "TH1S" => hist1::<i16>(&mut f, file, &key),
            "TH1I" => hist1::<i32>(&mut f, file, &key),
            "TH1L" => hist1::<i64>(&mut f, file, &key),
            "TH1F" => hist1::<f32>(&mut f, file, &key),
            "TH1D" => hist1::<f64>(&mut f, file, &key),
            "TH2C" => hist2::<i8>(&mut f, file, &key),
            "TH2S" => hist2::<i16>(&mut f, file, &key),
            "TH2I" => hist2::<i32>(&mut f, file, &key),
            "TH2L" => hist2::<i64>(&mut f, file, &key),
            "TH2F" => hist2::<f32>(&mut f, file, &key),
            "TH2D" => hist2::<f64>(&mut f, file, &key),
            "TH3C" => hist3::<i8>(&mut f, file, &key),
            "TH3S" => hist3::<i16>(&mut f, file, &key),
            "TH3I" => hist3::<i32>(&mut f, file, &key),
            "TH3L" => hist3::<i64>(&mut f, file, &key),
            "TH3F" => hist3::<f32>(&mut f, file, &key),
            "TH3D" => hist3::<f64>(&mut f, file, &key),
            "TProfile" => {
                let p: Profile1 = file.get(&key).expect("read");
                profile_facts!(f, &p, 1, [x_axis]);
            }
            "TProfile2D" => {
                let p: Profile2 = file.get(&key).expect("read");
                profile_facts!(f, &p, 2, [x_axis, y_axis]);
            }
            "TProfile3D" => {
                let p: Profile3 = file.get(&key).expect("read");
                profile_facts!(f, &p, 3, [x_axis, y_axis, z_axis]);
            }
            "TGraph" => {
                let g: Graph = file.get(&key).expect("read");
                graph_points(&mut f, g.name(), g.title(), g.x(), g.y(), g.y_range());
            }
            "TGraphErrors" => {
                let g: GraphErrors = file.get(&key).expect("read");
                graph_points(&mut f, g.name(), g.title(), g.x(), g.y(), g.y_range());
                f.put("ex", nums(g.ex()));
                f.put("ey", nums(g.ey()));
            }
            "TGraphAsymmErrors" => {
                let g: GraphAsymErrors = file.get(&key).expect("read");
                graph_points(&mut f, g.name(), g.title(), g.x(), g.y(), g.y_range());
                f.put("exlow", nums(g.ex_low()));
                f.put("exhigh", nums(g.ex_high()));
                f.put("eylow", nums(g.ey_low()));
                f.put("eyhigh", nums(g.ey_high()));
            }
            "TF1" => {
                let t: Function1 = file.get(&key).expect("read");
                f.put("name", text(t.name()));
                f.put("title", text(t.title()));
                f.put("parameters", nums(t.parameters()));
                f.put("parerrors", nums(t.par_errors()));
                f.put("parnames", Fact::Text(t.par_names().join(" ")));
                let (lo, hi) = t.domain();
                f.put("domain", Fact::Floats(vec![lo, hi]));
                f.put("fit", Fact::Floats(vec![t.chisquare(), f64::from(t.ndf())]));
                f.put("formula", text(t.formula()));
            }
            other => unreachable!("no model for {other}"),
        }
    }
    out
}

/// Every fact ROOT reports equals ours, and we report nothing ROOT does
/// not.
fn compare(label: &str, theirs: &Dump, ours: &Dump) {
    let mut differ = Vec::new();
    for ((key, field), fact) in theirs {
        if key == "FILE" {
            continue;
        }
        match ours.get(&(key.clone(), field.clone())) {
            Some(mine) if mine == fact => {}
            mine => differ.push(format!("{key} {field}: ROOT {fact:?}, rhizoid {mine:?}")),
        }
    }
    for k in ours.keys() {
        if !theirs.contains_key(k) {
            differ.push(format!("{} {}: only rhizoid reports it", k.0, k.1));
        }
    }
    assert!(differ.is_empty(), "{label}:\n{}", differ.join("\n"));
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!("rhizoid-root-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&p).expect("tmp");
        Self(p)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// We read the ROOT-written fixture as ROOT read it (no ROOT needed).
#[test]
fn we_read_root_written_objects() {
    let theirs = parse(&std::fs::read_to_string(data("root_hists.txt")).expect("dump"));
    let file = File::open(data("root_hists.root"), ReadOptions::new()).expect("open");
    assert!(file.diagnostics().is_empty(), "{:?}", file.diagnostics());
    compare("root_hists.root", &exact(theirs), &exact(our_dump(&file)));
}

/// A fresh file written by the ROOT at hand reads the same way.
#[test]
fn we_read_what_this_root_writes() {
    let Some(root) = root() else { return };
    let dir = TempDir::new("make");
    let path = dir.0.join("made.root");
    let made = run_root(&root, "root_make.C", &path);
    assert!(
        made.status.success(),
        "{}",
        String::from_utf8_lossy(&made.stderr)
    );
    let file = File::open(&path, ReadOptions::new()).expect("open");
    compare("made by ROOT", &root_dump(&root, &path), &our_dump(&file));
}

/// A deterministic source of test values.
struct Values(u32);

impl Values {
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        f64::from(self.0 % 10_000) / 100.0
    }

    fn vec(&mut self, n: usize) -> Vec<f64> {
        (0..n).map(|_| self.next()).collect()
    }

    #[expect(clippy::cast_possible_truncation, reason = "test values fit")]
    fn ints<T: TryFrom<i64>>(&mut self, n: usize) -> Vec<T> {
        (0..n)
            .map(|_| T::try_from(self.next() as i64 % 100).ok().expect("fits"))
            .collect()
    }

    fn stats(&mut self) -> HistStats {
        let mut s = HistStats::default();
        s.entries = 1000.0;
        for v in [
            &mut s.tsumw,
            &mut s.tsumw2,
            &mut s.tsumwx,
            &mut s.tsumwx2,
            &mut s.tsumwy,
            &mut s.tsumwy2,
            &mut s.tsumwxy,
            &mut s.tsumwz,
            &mut s.tsumwz2,
            &mut s.tsumwxz,
            &mut s.tsumwyz,
        ] {
            *v = self.next();
        }
        s
    }
}

fn axis(n: u32, lo: f64, hi: f64, title: &str) -> Axis {
    Axis::uniform(n, lo, hi).expect("axis").with_title(title)
}

/// Writes one object of every modeled class, built from data.
#[expect(
    clippy::too_many_lines,
    reason = "one object per class, read top to bottom"
)]
fn write_every_class(f: &FileWriter, longs: bool) -> rhizoid_io::Result<()> {
    let mut v = Values(0x2545_f491);
    let var = || {
        Axis::variable(&[0.0, 0.5, 2.0, 2.5])
            .expect("axis")
            .with_title("y")
    };

    macro_rules! h1 {
        ($t:ty, $name:literal, $cells:ident) => {{
            let mut h = Hist1::<$t>::new($name, concat!("a ", $name), axis(4, -1.0, 1.0, "x"));
            h.set_values_flow(v.$cells(6))?;
            *h.stats_mut() = v.stats();
            f.put($name, &h)?;
        }};
    }
    h1!(i8, "h1c", ints);
    h1!(i16, "h1s", ints);
    h1!(i32, "h1i", ints);
    if longs {
        h1!(i64, "h1l", ints);
    }
    let mut h1f = Hist1::<f32>::new("h1f", "a TH1F", var());
    #[expect(clippy::cast_possible_truncation, reason = "test values")]
    h1f.set_values_flow(v.vec(5).into_iter().map(|x| x as f32).collect())?;
    f.put("h1f", &h1f)?;
    let mut h1d = Hist1::<f64>::new("h1d", "a TH1D", axis(4, -1.0, 1.0, "x [GeV]"));
    h1d.set_values_flow(v.vec(6))?;
    h1d.set_sumw2(v.vec(6))?;
    *h1d.stats_mut() = v.stats();
    f.put("h1d", &h1d)?;

    macro_rules! h2 {
        ($t:ty, $name:literal, $cells:ident) => {{
            let mut h = Hist2::<$t>::new($name, $name, axis(3, 0.0, 3.0, "x"), var());
            h.set_values_flow(v.$cells(25))?;
            *h.stats_mut() = v.stats();
            f.put($name, &h)?;
        }};
    }
    h2!(i8, "h2c", ints);
    h2!(i16, "h2s", ints);
    h2!(i32, "h2i", ints);
    if longs {
        h2!(i64, "h2l", ints);
    }
    h2!(f64, "h2d", vec);
    let mut h2f = Hist2::<f32>::new(
        "h2f",
        "a TH2F",
        axis(2, 0.0, 2.0, ""),
        axis(2, 0.0, 2.0, ""),
    );
    h2f.set_sumw2(v.vec(16))?;
    f.put("h2f", &h2f)?;

    macro_rules! h3 {
        ($t:ty, $name:literal, $cells:ident) => {{
            let mut h = Hist3::<$t>::new(
                $name,
                $name,
                axis(2, 0.0, 2.0, "x"),
                axis(2, -1.0, 1.0, "y"),
                axis(1, 0.0, 5.0, "z"),
            );
            h.set_values_flow(v.$cells(48))?;
            *h.stats_mut() = v.stats();
            f.put($name, &h)?;
        }};
    }
    h3!(i8, "h3c", ints);
    h3!(i16, "h3s", ints);
    h3!(i32, "h3i", ints);
    if longs {
        h3!(i64, "h3l", ints);
    }
    h3!(f64, "h3d", vec);
    let h3f = Hist3::<f32>::new(
        "h3f",
        "empty TH3F",
        axis(2, 0.0, 2.0, ""),
        axis(2, 0.0, 2.0, ""),
        axis(2, 0.0, 2.0, ""),
    );
    f.put("h3f", &h3f)?;

    let mut p1 = Profile1::new("p1", "a TProfile", axis(4, -2.0, 2.0, "x"));
    p1.set_values_flow(v.vec(6))?;
    p1.set_sumw2(v.vec(6))?;
    p1.set_bin_entries(v.vec(6))?;
    p1.set_bin_sumw2(v.vec(6))?;
    p1.set_error_mode(ErrorMode::Spread);
    p1.set_value_range(-10.0, 10.0);
    p1.set_value_sums(v.next(), v.next());
    *p1.stats_mut() = v.stats();
    f.put("p1", &p1)?;
    let mut p2 = Profile2::new("p2", "a TProfile2D", axis(2, 0.0, 2.0, "x"), var());
    p2.set_values_flow(v.vec(20))?;
    p2.set_sumw2(v.vec(20))?;
    p2.set_bin_entries(v.vec(20))?;
    p2.set_value_sums(v.next(), v.next());
    *p2.stats_mut() = v.stats();
    f.put("p2", &p2)?;
    let mut p3 = Profile3::new(
        "p3",
        "a TProfile3D",
        axis(1, 0.0, 1.0, ""),
        axis(1, 0.0, 1.0, ""),
        axis(1, 0.0, 1.0, ""),
    );
    p3.set_values_flow(v.vec(27))?;
    p3.set_sumw2(v.vec(27))?;
    p3.set_bin_entries(v.vec(27))?;
    p3.set_error_mode(ErrorMode::SpreadG);
    *p3.stats_mut() = v.stats();
    f.put("p3", &p3)?;

    let (x, y) = (v.vec(5), v.vec(5));
    f.put("g", &Graph::new("g", "a TGraph", x.clone(), y.clone())?)?;
    f.put(
        "ge",
        &GraphErrors::new(
            "ge",
            "a TGraphErrors",
            x.clone(),
            y.clone(),
            v.vec(5),
            v.vec(5),
        )?,
    )?;
    let mut ga = GraphAsymErrors::new(
        "ga",
        "a TGraphAsymmErrors",
        x,
        y,
        [v.vec(5), v.vec(5), v.vec(5), v.vec(5)],
    )?;
    ga.set_y_range(-5.0, 50.0);
    f.put("ga", &ga)?;
    let mut fit = Function1::new("fit", "[norm]*exp(-x/[tau])", 0.0, 5.0, vec![2.0, 1.5])?;
    fit.set_par_errors(vec![0.25, 0.125])?;
    fit.set_fit(12.5, 9);
    f.put("fit", &fit)?;
    f.put("named", &Named::new("named", "a TNamed"))?;
    f.put("s", &StringObject::new("written by rhizoid"))
}

/// ROOT reads every object we build as we do.
#[test]
fn root_reads_our_objects() {
    let Some(root) = root() else { return };
    let dir = TempDir::new("ours");
    let path = dir.0.join("ours.root");
    let longs = has_long_histograms(&root);
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    write_every_class(&f, longs).expect("write");
    f.finish().expect("write");
    let theirs = root_dump(&root, &path);
    let ours = our_dump(&File::open(&path, ReadOptions::new()).expect("open"));
    compare("written by rhizoid", &theirs, &ours);
    assert_eq!(
        theirs.keys().filter(|(_, f)| f == "class").count(),
        if longs { 27 } else { 24 },
        "ROOT lists every object"
    );
}

/// Built from cells and a number of entries alone, histograms and profiles
/// have in ROOT that number, and the mean and spread of their bins in range;
/// merged with themselves, twice the number and the same mean and spread.
#[test]
fn root_computes_the_statistics_of_histograms_with_entries() {
    // The first and last bins of each axis, hence the mean and the spread;
    // the underflow of every axis counts in the entries alone.
    let cells = |n: usize, bins: [usize; 2], underflow: f64| {
        let mut v = vec![0.0; n];
        v[0] = underflow;
        for bin in bins {
            v[bin] = 2.0;
        }
        v
    };
    let (x, y, z) = (
        || axis(2, 0.0, 2.0, "x"),
        || axis(2, 0.0, 20.0, "y"),
        || axis(2, 0.0, 200.0, "z"),
    );
    let dir = TempDir::new("entries");
    let path = dir.0.join("entries.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("create");
    macro_rules! put {
        ($key:literal, $h:expr, $n:literal, $bins:expr) => {{
            let h = $h.with_values_flow(cells($n, $bins, 3.0)).expect("cells");
            let h = h.with_entries(7.0);
            assert_eq!(h.stats().entries.to_bits(), 7.0_f64.to_bits());
            f.put($key, &h).expect("put");
        }};
        ($key:literal, $p:expr, $n:literal, $bins:expr, profile) => {{
            let mut p = $p;
            p.set_bin_entries(cells($n, $bins, 3.0)).expect("entries");
            // Without them, ROOT 6.42 crashes in GetMean and Clone.
            p.set_sumw2(cells($n, $bins, 3.0)).expect("sumw2");
            put!($key, p, $n, $bins);
        }};
    }
    put!("h1", Hist1::<f64>::new("h1", "", x()), 4, [1, 2]);
    put!("h2", Hist2::<f64>::new("h2", "", x(), y()), 16, [5, 10]);
    put!(
        "h3",
        Hist3::<f64>::new("h3", "", x(), y(), z()),
        64,
        [21, 42]
    );
    put!("p1", Profile1::new("p1", "", x()), 4, [1, 2], profile);
    put!(
        "p2",
        Profile2::new("p2", "", x(), y()),
        16,
        [5, 10],
        profile
    );
    put!(
        "p3",
        Profile3::new("p3", "", x(), y(), z()),
        64,
        [21, 42],
        profile
    );
    f.finish().expect("finish");

    if let Some(root) = root() {
        let script = r#"{ TFile f("PATH");
            for (auto key : {"h1", "h2", "h3", "p1", "p2", "p3"}) {
                auto h = f.Get<TH1>(key);
                auto sum = (TH1 *)h->Clone();
                TList others;
                others.Add(h);
                sum->Merge(&others);
                for (auto one : {h, sum}) {
                    printf("STATS %s %g", key, one->GetEntries());
                    for (int a = 1; a <= h->GetDimension(); a++)
                        printf(" %g %g", one->GetMean(a), one->GetStdDev(a));
                    printf("\n");
                }
            } }"#;
        let out = std::process::Command::new(root)
            .args(["-b", "-q", "-l", "-e"])
            .arg(script.replace("PATH", &path.display().to_string()))
            .output()
            .expect("run root");
        let stdout = String::from_utf8_lossy(&out.stdout);
        let found: Vec<&str> = stdout
            .lines()
            .filter_map(|l| l.strip_prefix("STATS "))
            .collect();
        assert_eq!(
            found,
            [
                "h1 7 1 0.5",
                "h1 14 1 0.5",
                "h2 7 1 0.5 10 5",
                "h2 14 1 0.5 10 5",
                "h3 7 1 0.5 10 5 100 50",
                "h3 14 1 0.5 10 5 100 50",
                "p1 7 1 0.5",
                "p1 14 1 0.5",
                "p2 7 1 0.5 10 5",
                "p2 14 1 0.5 10 5",
                "p3 7 1 0.5 10 5 100 50",
                "p3 14 1 0.5 10 5 100 50",
            ],
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

/// Our objects read back as we wrote them, without ROOT.
#[test]
fn our_objects_read_back() {
    let dir = TempDir::new("back");
    let path = dir.0.join("back.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    write_every_class(&f, true).expect("write");
    f.finish().expect("write");
    let file = File::open(&path, ReadOptions::new()).expect("open");
    let dump = our_dump(&file);
    assert_eq!(dump.keys().filter(|(_, f)| f == "class").count(), 27);
    assert!(file.check().expect("check").is_ok());
}

/// ROOT's objects, read by us and written back, read in ROOT exactly as
/// before: the members the models do not expose (the fitted function, line
/// colours, …) are kept.
#[test]
fn root_reads_root_objects_we_rewrite() {
    let Some(root) = root() else { return };
    let original = File::open(data("root_hists.root"), ReadOptions::new()).expect("open");
    let dir = TempDir::new("rewrite");
    let path = dir.0.join("rewritten.root");
    let longs = has_long_histograms(&root);
    // What this ROOT cannot read, left out.
    let skipped: Vec<String> = original
        .keys()
        .filter(|k| !longs && LONG_HISTOGRAMS.contains(&k.class_name()))
        .map(|k| k.name().to_owned())
        .collect();
    let f = FileWriter::create(&path, WriteOptions::new()).expect("rewrite");
    for k in original.keys() {
        let name = k.name().to_owned();
        if skipped.contains(&name) {
            continue;
        }
        macro_rules! copy {
            ($t:ty) => {
                f.put(&name, &original.get::<$t>(&name).expect("rewrite"))
                    .expect("rewrite")
            };
        }
        match k.class_name() {
            "TH1C" => copy!(Hist1<i8>),
            "TH1S" => copy!(Hist1<i16>),
            "TH1I" => copy!(Hist1<i32>),
            "TH1L" => copy!(Hist1<i64>),
            "TH1F" => copy!(Hist1<f32>),
            "TH1D" => copy!(Hist1<f64>),
            "TH2C" => copy!(Hist2<i8>),
            "TH2S" => copy!(Hist2<i16>),
            "TH2I" => copy!(Hist2<i32>),
            "TH2L" => copy!(Hist2<i64>),
            "TH2F" => copy!(Hist2<f32>),
            "TH2D" => copy!(Hist2<f64>),
            "TH3C" => copy!(Hist3<i8>),
            "TH3S" => copy!(Hist3<i16>),
            "TH3I" => copy!(Hist3<i32>),
            "TH3L" => copy!(Hist3<i64>),
            "TH3F" => copy!(Hist3<f32>),
            "TH3D" => copy!(Hist3<f64>),
            "TProfile" => copy!(Profile1),
            "TProfile2D" => copy!(Profile2),
            "TProfile3D" => copy!(Profile3),
            "TGraph" => copy!(Graph),
            "TGraphErrors" => copy!(GraphErrors),
            "TGraphAsymmErrors" => copy!(GraphAsymErrors),
            "TF1" => copy!(Function1),
            "TNamed" => copy!(Named),
            "TObjString" => copy!(StringObject),
            other => unreachable!("no model for {other}"),
        }
    }
    f.finish().expect("rewrite");
    let before = parse(&std::fs::read_to_string(data("root_hists.txt")).expect("dump"));
    let after = root_dump(&root, &path);
    let mut differ = Vec::new();
    // The dump names objects with their cycle: `h1l;1`.
    let kept = |key: &str| !skipped.iter().any(|s| key.split(';').next() == Some(s));
    for (k, fact) in before.iter().filter(|(k, _)| kept(&k.0)) {
        if after.get(k) != Some(fact) {
            differ.push(format!(
                "{} {}: before {fact:?}, after {:?}",
                k.0,
                k.1,
                after.get(k)
            ));
        }
    }
    assert!(differ.is_empty(), "{}", differ.join("\n"));
}

/// What `root_functions.C` prints: `(function, field)` → the rest.
/// `allowed` are lines this ROOT is expected to print; any other error or
/// warning fails the test.
fn root_functions(root: &str, file: &Path, allowed: &[&str]) -> BTreeMap<(String, String), String> {
    let out = run_root(root, "root_functions.C", file);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "ROOT failed: {stderr}");
    for line in stdout.lines().chain(stderr.lines()) {
        if allowed.contains(&line.trim()) {
            continue;
        }
        assert!(
            !(line.contains("Error in <") || line.contains("Warning in <")),
            "ROOT complained reading our functions: {line}"
        );
    }
    stdout
        .lines()
        .filter_map(|line| {
            let mut parts = line.splitn(3, ' ');
            let (name, field) = (parts.next()?, parts.next()?);
            Some((
                (name.to_owned(), field.to_owned()),
                parts.next().unwrap_or_default().to_owned(),
            ))
        })
        .collect()
}

/// What a function built should give at x.
type Expected = fn(f64) -> f64;

/// Functions built from formulas, each with what it should give at x.
fn built_functions() -> Vec<(Function1, Expected)> {
    let mut cases: Vec<(Function1, Expected)> = Vec::new();
    let line = Function1::new("straight", "[0]*x+[1]", -1.0, 7.0, vec![1.5, -0.25]).expect("line");
    cases.push((line, |x| 1.5 * x - 0.25));
    // Named parameters, in ROOT's order (norm, tau), spaces, everything set.
    let mut decay = Function1::new(
        "decay",
        "[norm] * exp(-x / [tau])",
        0.0,
        5.0,
        vec![2.0, 1.5],
    )
    .expect("decay");
    decay.set_title("a decay");
    decay.set_par_errors(vec![0.25, 0.125]).expect("errors");
    decay
        .set_par_limits(vec![0.0, 0.5], vec![10.0, 3.0])
        .expect("limits");
    decay.set_npx(200).expect("npx");
    decay.set_fit(12.5, 9);
    cases.push((decay, |x| 2.0 * (-x / 1.5).exp()));
    // A constant: a formula of no variable.
    let constant = Function1::new("constant", "[0]", 0.0, 1.0, vec![4.25]).expect("constant");
    cases.push((constant, |_| 4.25));
    // `[2]` makes three parameters; the middle one is not used.
    let gap = Function1::new("gap", "[0]+[2]*x", 0.0, 2.0, vec![1.0, 99.0, 3.0]).expect("gap");
    cases.push((gap, |x| 1.0 + 3.0 * x));
    // An operator ROOT rewrites (`^`), a C++ function, and saved values.
    let mut peak = Function1::new(
        "peak",
        "[c]*TMath::Gaus(x,[mu],[s])+x^2*[a]",
        -2.0,
        2.0,
        vec![0.5, 3.0, 0.25, 1.0],
    )
    .expect("peak");
    peak.set_saved(vec![10.0, 20.0, 30.0, 40.0, 50.0], -2.0, 2.0)
        .expect("saved");
    cases.push((peak, |x| {
        0.5 * x * x + 3.0 * (-0.5 * ((x - 0.25) / 1.0_f64).powi(2)).exp()
    }));
    // ROOT's own, read and changed: its new values in ROOT's TFormula.
    let mut read: Function1 = File::open(data("root_hists.root"), ReadOptions::new())
        .expect("open")
        .get("line")
        .expect("line");
    read.set_parameters(vec![2.0, 3.0]).expect("values");
    read.set_npx(50).expect("npx");
    read.set_title("changed");
    read.set_par_limits(vec![0.0, 1.0], vec![5.0, 4.0])
        .expect("limits");
    read.set_saved(vec![1.0, 2.0, 3.0, 4.0, 5.0], -1.0, 7.0)
        .expect("saved");
    cases.push((read, |x| 2.0 * x + 3.0));
    // ROOT's shortcuts, expanded: a gaussian on a straight line.
    let shortcuts = Function1::new(
        "shortcuts",
        "gaus(0) + pol1(3)",
        -2.0,
        2.0,
        vec![2.0, 0.5, 0.75, 1.0, -0.25],
    )
    .expect("shortcuts");
    cases.push((shortcuts, |x| {
        2.0 * (-0.5 * ((x - 0.5) / 0.75_f64).powi(2)).exp() + 1.0 - 0.25 * x
    }));
    // Linear parts, each multiplied by a parameter.
    let linear =
        Function1::new("linear", "1 ++ x ++ x*x", -1.0, 3.0, vec![0.5, -1.0, 2.0]).expect("linear");
    cases.push((linear, |x| 0.5 - x + 2.0 * x * x));
    // Sampled points only: ROOT evaluates them interpolated, between them
    // too (here at 0.5 and 1.5), and is 0 outside.
    let sampled = Function1::sampled("sampled", vec![1.0, 3.0, 2.0], 0.0, 2.0).expect("sampled");
    cases.push((sampled, |x| if x <= 1.0 { 1.0 + 2.0 * x } else { 4.0 - x }));
    cases
}

/// What `TF1::GetSave` gives at x from saved values (`n + 1` values, then
/// xmin and xmax): linear interpolation between them, 0 outside.
fn interpolate(saved: &[f64], x: f64) -> f64 {
    let [values @ .., xmin, xmax] = saved else {
        return 0.0;
    };
    let np = u32::try_from(values.len() - 1).expect("few values");
    let dx = (xmax - xmin) / f64::from(np);
    if x < *xmin || x > *xmax {
        return 0.0;
    }
    // `Int_t((x - xmin) / dx)`, at most `np - 1`.
    let bin = (0..np)
        .rev()
        .find(|&b| f64::from(b) <= (x - xmin) / dx)
        .unwrap_or(0)
        .min(np - 1);
    let xlow = xmin + f64::from(bin) * dx;
    let xup = xlow + dx;
    let i = usize::try_from(bin).expect("an index");
    let (ylow, yup) = (values[i], values[i + 1]);
    ((xup * ylow - xlow * yup) + x * (yup - ylow)) / dx
}

/// Functions built from formulas read in ROOT as built: ROOT compiles
/// them, and they evaluate to what the formula says, with the parameters,
/// names, errors, limits and saved values given.
#[test]
fn root_evaluates_functions_we_build() {
    let Some(root) = root() else { return };
    let dir = TempDir::new("functions");
    let path = dir.0.join("functions.root");
    let cases = built_functions();
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    for (func, _) in &cases {
        f.put(func.name(), func).expect("write");
    }
    f.finish().expect("write");

    let theirs = root_functions(&root, &path, &[]);
    let get = |name: &str, field: &str| -> &str {
        theirs
            .get(&(name.to_owned(), field.to_owned()))
            .expect("a fact ROOT reports of every function")
    };
    let floats = |s: &str| -> Vec<f64> {
        s.split_whitespace()
            .map(|x| x.parse().expect("a float"))
            .collect()
    };
    let close = |a: f64, b: f64| (a - b).abs() <= 1e-12 * a.abs().max(b.abs()).max(1.0);
    for (func, expected) in &cases {
        let name = func.name();
        let (lo, hi) = func.domain();
        let xs: Vec<f64> = (0..=4)
            .map(|i| lo + f64::from(i) * (hi - lo) / 4.0)
            .collect();
        let eval = floats(get(name, "eval"));
        assert_eq!(eval.len(), 5, "{name}");
        for (x, y) in xs.iter().zip(&eval) {
            assert!(
                close(*y, expected(*x)),
                "{name}({x}): ROOT {y}, expected {}",
                expected(*x)
            );
        }
        assert_eq!(floats(get(name, "parameters")), func.parameters(), "{name}");
        assert_eq!(get(name, "parnames"), func.par_names().join(" "), "{name}");
        assert_eq!(floats(get(name, "parerrors")), func.par_errors(), "{name}");
        let (min, max) = func.par_limits();
        let limits: Vec<f64> = min.iter().zip(max).flat_map(|(a, b)| [*a, *b]).collect();
        assert_eq!(floats(get(name, "parlimits")), limits, "{name}");
        assert_eq!(get(name, "npx"), func.npx().to_string(), "{name}");
        assert_eq!(get(name, "title"), func.title(), "{name}");
        assert_eq!(
            floats(get(name, "fit")),
            [func.chisquare(), f64::from(func.ndf())],
            "{name}"
        );
        // ROOT rewrites `^` when it reads the formula.
        if !func.formula().contains('^') {
            assert_eq!(get(name, "formula"), func.formula(), "{name}");
        }
        // ROOT interpolates the saved values, and has none of the others.
        let save = floats(get(name, "save"));
        assert_eq!(save.len(), xs.len(), "{name}");
        for (got, x) in save.iter().zip(&xs) {
            let want = interpolate(func.saved(), *x);
            assert!(
                close(*got, want),
                "{name} saved at {x}: ROOT {got}, given {want}"
            );
        }
    }
    assert_eq!(
        get("peak", "formula"),
        "[c]*TMath::Gaus(x,[mu],[s])+TMath::Sq(x)*[a]"
    );
}

/// What ROOT makes of an expression in a process of its own: `Some` of
/// its formula if it made a function of it without a complaint, `None` if
/// it crashed, complained, did not compile it, or ran past a minute.
fn root_builds(root: &str, dir: &Path, expression: &str) -> Option<String> {
    let path = dir.join("expression.txt");
    std::fs::write(&path, expression).expect("write");
    let mut child = std::process::Command::new(root)
        .args(["-b", "-q", "-l"])
        .arg(format!(
            "{}(\"{}\")",
            macro_path("root_formula.C").display(),
            path.display()
        ))
        // To files: a pipe left unread could fill and stop ROOT.
        .stdout(std::fs::File::create(dir.join("stdout.txt")).expect("stdout"))
        .stderr(std::fs::File::create(dir.join("stderr.txt")).expect("stderr"))
        .spawn()
        .expect("run root");
    let start = std::time::Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().expect("wait") {
            break status;
        }
        if start.elapsed() > std::time::Duration::from_secs(60) {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap_or_default();
    let (stdout, stderr) = (read("stdout.txt"), read("stderr.txt"));
    let complained = stdout
        .lines()
        .chain(stderr.lines())
        .any(|l| l.contains("Error in <") || l.contains("error:") || l.contains("Break"));
    if !status.success() || complained || !stdout.contains("VALID 1") {
        return None;
    }
    stdout
        .lines()
        .find_map(|l| l.strip_prefix("FORMULA "))
        .map(str::to_owned)
}

/// Expressions rhizoid refuses, and ROOT does not make a function of
/// either (it crashes or does not compile what it rewrote; a ROOT still
/// running after a minute is stopped, though none was seen to loop), each
/// in a ROOT of its own; one ROOT makes into another function; and the
/// same written as rhizoid says, which ROOT builds, to the formula rhizoid
/// writes from 6.42 on (rhizoid rewrites powers as 6.42 does).
#[test]
fn what_rhizoid_refuses_root_cannot_build() {
    let Some(root) = root() else { return };
    let rewrites_as_ours = root_version(&root) >= 6_42_00;
    let dir = TempDir::new("formulas");
    // Each with as many values as it has parameters, so that it is refused
    // for its formula, not for its values.
    for (expression, values) in [
        ("gaus)", 3),
        (")x)^2", 0),
        ("(x", 0),
        ("x)", 0),
        ("x]", 0),
        ("{x", 0),
        ("{(x})", 0),
        ("x+\"(\"", 0),
        ("(x++x)", 2),
        ("2^^^3", 0),
        ("x^^2", 0),
        ("x**", 0),
        ("x+", 0),
        ("*x", 0),
        ("x+*2", 0),
        ("x!", 0),
        ("max(x,)", 0),
        ("x*()", 0),
        ("x^!x", 0),
        ("x^--x", 0),
        ("x^+-2", 0),
        ("{x}+1", 0),
        ("x*{1}", 0),
        ("{x,1}", 0),
        ("x^{2,3}", 0),
        ("max(x^2,3)", 0),
        ("max(3,x^3)", 0),
        ("max(x^2,x^3)", 0),
        ("x>0?x^2:1", 0),
        ("x>0?1:x^2", 0),
    ] {
        let refused = Function1::new("f", expression, -1.0, 1.0, vec![0.5; values])
            .expect_err(expression)
            .to_string();
        assert!(
            refused.starts_with(&format!("the formula `{expression}` "))
                && !refused.contains("one value per parameter"),
            "{refused}"
        );
        assert_eq!(
            root_builds(&root, &dir.0, expression),
            None,
            "ROOT builds `{expression}`"
        );
    }
    // A power that starts with a sign and `(`: ROOT ends it at the first
    // operator inside, and builds another function.
    assert!(Function1::new("f", "x^-(x+1)", -1.0, 1.0, vec![]).is_err());
    if rewrites_as_ours {
        assert_eq!(
            root_builds(&root, &dir.0, "x^-(x+1)").as_deref(),
            Some("pow(x,-(x)+1)")
        );
    }
    for expression in [
        "max((x^2),3.)",
        "max(3.,(x^3))",
        "x>0?(x^2):1",
        "x>0?1:(x^2)",
        "x^max(1.,x)",
        "x^(!x)",
        "x^(-(x+1))",
        "{x*2}",
    ] {
        let built = Function1::new("f", expression, -1.0, 1.0, vec![]).expect(expression);
        let theirs = root_builds(&root, &dir.0, expression);
        assert!(theirs.is_some(), "ROOT does not build `{expression}`");
        if rewrites_as_ours {
            assert_eq!(theirs.as_deref(), Some(built.formula()), "{expression}");
        }
    }
}

/// Every function of ROOT's own `root_function_kinds.root` (its shortcuts
/// alone and in sums, linear parts, convolutions, sampled points), built
/// from its expression and values, then read by ROOT: ROOT reads ours as
/// it reads its own, evaluations included. A ROOT that cannot evaluate a
/// convolution (no Fourier transform) checks the others, and says so.
#[test]
#[expect(clippy::print_stderr, reason = "says what is not checked")]
fn root_reads_functions_of_every_kind_as_its_own() {
    let Some(root) = root() else { return };
    let fft = has_fft(&root);
    let fixture = data("root_function_kinds.root");
    let file = File::open(&fixture, ReadOptions::new()).expect("open");
    let mut ours = Vec::new();
    let mut convolutions = Vec::new();
    for key in file.keys() {
        let name = key.name().to_owned();
        let theirs: Function1 = file.get(&name).expect("function");
        if theirs.title().contains("CONV") {
            convolutions.push(name.clone());
            if !fft {
                continue;
            }
        }
        let built = if name == "sampled" {
            let saved = theirs.saved();
            Function1::sampled(&name, saved[..saved.len() - 2].to_vec(), 0.0, 2.0)
        } else {
            let values = (0..theirs.parameters().len())
                .map(|i| 0.5 + f64::from(u32::try_from(i).expect("few")))
                .collect();
            Function1::new(&name, theirs.title(), -1.0, 1.0, values)
        };
        ours.push(built.expect(&name));
    }
    assert_eq!(convolutions.len(), 2, "the fixture's convolutions");
    if !fft {
        eprintln!(
            "this ROOT has no Fourier transform (TVirtualFFT, FFTW) to evaluate convolutions \
             with: {convolutions:?} are not checked"
        );
    }
    let dir = TempDir::new("function-kinds");
    let path = dir.0.join("kinds.root");
    let f = FileWriter::create(&path, WriteOptions::new()).expect("write");
    for func in &ours {
        f.put(func.name(), func).expect("write");
    }
    f.finish().expect("write");
    // Not the line naming the file, nor the convolutions ROOT cannot
    // evaluate, of which it complains.
    let facts = |file: &Path, allowed: &[&str]| {
        let mut facts = root_functions(&root, file, allowed);
        facts.retain(|(name, _), _| name != "Processing" && (fft || !convolutions.contains(name)));
        facts
    };
    let want = facts(&fixture, if fft { &[] } else { &NO_FFT });
    let got = facts(&path, &[]);
    assert_eq!(got.len(), want.len(), "{got:?}");
    let checked = if fft { 47 } else { 47 - convolutions.len() };
    assert_eq!(want.len(), checked * 10);
    for (fact, value) in &want {
        assert_eq!(got.get(fact), Some(value), "{fact:?}");
    }
}
