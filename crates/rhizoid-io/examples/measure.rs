//! Reads everything in local ROOT files and says, item by item, what it
//! could not: every key decoded (as a [`Value`] where no typed reader
//! applies), every branch of every `TTree` and every field of every
//! `RNTuple` read in full.
//!
//! ```text
//! cargo run --release -p rhizoid-io --example measure -- [--out FILE] PATH…
//! ```
//!
//! A path is a file or a directory, searched for `*.root`. Each file is
//! read in a process of its own, killed past `MEASURE_TIMEOUT` seconds (300
//! by default) or `MEASURE_MEM_MB` of resident memory (3000): one file that
//! hangs, crashes or eats memory does not stop the others, and the item it
//! was at is the one blamed.
//!
//! Every item ends as one of
//! - `ok`;
//! - `refused`: an error, with its kind and message;
//! - `undecoded`: read, with objects kept as their bytes or misread (an
//!   object that did not end where its byte count says);
//! - `panicked`: a panic, caught (always a bug);
//! - `crashed`, `timeout`, `memory`: the process died, ran past its time or
//!   past its memory, at that item.
//!
//! Other diagnostics an item raised are listed with it. `--out` writes
//! every item as a line `file TAB kind TAB path TAB status TAB detail`;
//! the summary goes to standard output. The exit status is a failure when
//! an item panicked or crashed: the nightly `measure` job.

#![expect(clippy::print_stdout, clippy::print_stderr, reason = "an example")]

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use rhizoid_io::columnar::Column;
use rhizoid_io::ntuple::Field;
use rhizoid_io::tree::{Branch, Tree};
use rhizoid_io::{Directory, DynObject, File, RNTuple, Value};

// ---------------------------------------------------------------------------
// The child: one file, one line an item.

/// A field of a protocol line: no tabs, no line breaks.
fn clean(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c == '\t' || c == '\n' || c == '\r' {
                ' '
            } else {
                c
            }
        })
        .collect()
}

/// What one item came to.
enum Outcome {
    Ok,
    Refused(String),
    Undecoded(String),
}

/// An error as `Kind: first line`.
fn refusal(e: &rhizoid_io::Error) -> Outcome {
    let text = e.to_string();
    Outcome::Refused(format!(
        "{:?}: {}",
        e.kind(),
        text.lines().next().unwrap_or_default()
    ))
}

/// The classes of the objects kept undecoded in a value.
fn opaque(v: &Value, out: &mut BTreeSet<String>) {
    match v {
        Value::Opaque { class, .. } => {
            out.insert(class.clone());
        }
        Value::List(items) => items.iter().for_each(|x| opaque(x, out)),
        Value::Object(o) => opaque_in(o, out),
        _ => {}
    }
}

fn opaque_in(o: &DynObject, out: &mut BTreeSet<String>) {
    for base in o.bases() {
        opaque_in(base, out);
    }
    o.members().for_each(|(_, m)| opaque(m, out));
}

fn opaque_column(c: &Column, out: &mut BTreeSet<String>) {
    match c {
        Column::Objects(values) => values.iter().for_each(|v| opaque(v, out)),
        Column::List { items, .. } | Column::Array { items, .. } => opaque_column(items, out),
        Column::Struct { fields, .. } => fields.iter().for_each(|(_, c)| opaque_column(c, out)),
        Column::Union { alternatives, .. } => {
            for c in alternatives {
                opaque_column(c, out);
            }
        }
        _ => {}
    }
}

/// Reads one file, writing a `BEGIN` line before each item and an `END`
/// line after it, and `DIAG` lines for the diagnostics it raised.
struct Child {
    file: Option<File>,
    seen: usize,
}

impl Child {
    fn item(&mut self, kind: &str, path: &str, read: impl FnOnce() -> Outcome) {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "BEGIN\t{kind}\t{}", clean(path));
        let _ = out.flush();
        drop(out);
        let outcome = catch_unwind(AssertUnwindSafe(read));
        // An object that did not end at its byte count was misread, though
        // it read: undecoded, whatever else.
        let mut misread = Vec::new();
        let mut diags = Vec::new();
        if let Some(file) = &self.file {
            let all = file.diagnostics();
            for d in all.iter().skip(self.seen) {
                if d.message().contains("byte count") {
                    misread.push(d.message().to_owned());
                } else {
                    diags.push(format!("{:?}: {}", d.kind(), d.message()));
                }
            }
            self.seen = all.len();
        }
        let (status, detail) = match outcome {
            Err(p) => {
                let message = p
                    .downcast_ref::<String>()
                    .cloned()
                    .or_else(|| p.downcast_ref::<&str>().map(|s| (*s).to_owned()))
                    .unwrap_or_default();
                ("panicked", message)
            }
            Ok(Outcome::Refused(m)) => ("refused", m),
            Ok(Outcome::Undecoded(m)) => ("undecoded", m),
            Ok(Outcome::Ok) if !misread.is_empty() => (
                "undecoded",
                format!("misread: {}", misread.first().cloned().unwrap_or_default()),
            ),
            Ok(Outcome::Ok) => ("ok", String::new()),
        };
        let mut out = std::io::stdout().lock();
        for d in diags.iter().take(5) {
            let _ = writeln!(out, "DIAG\t{kind}\t{}\t{}", clean(path), clean(d));
        }
        let _ = writeln!(
            out,
            "END\t{kind}\t{}\t{status}\t{}",
            clean(path),
            clean(&detail)
        );
        let _ = out.flush();
    }
}

fn all_branches<'t>(b: &'t Branch, out: &mut Vec<&'t Branch>) {
    out.push(b);
    for c in b.branches() {
        all_branches(c, out);
    }
}

fn all_fields<'a>(f: Field<'a>, out: &mut Vec<Field<'a>>) {
    let subs = f.fields();
    out.push(f);
    for s in subs {
        all_fields(s, out);
    }
}

/// A branch read in full: as it reads, else as values.
fn read_branch(tree: &Tree, name: &str) -> Outcome {
    let column = match tree.read(name, ..) {
        Ok(c) => c,
        Err(e) => match tree.column::<Value>(name).and_then(|c| c.read(..)) {
            Ok(values) => Column::Objects(values),
            Err(_) => return refusal(&e),
        },
    };
    let mut kept = BTreeSet::new();
    opaque_column(&column, &mut kept);
    kept_outcome(kept)
}

fn read_field(nt: &RNTuple, path: &str) -> Outcome {
    match nt.read(path, ..) {
        Ok(column) => {
            let mut kept = BTreeSet::new();
            opaque_column(&column, &mut kept);
            kept_outcome(kept)
        }
        Err(e) => refusal(&e),
    }
}

/// `Ok`, or the classes kept undecoded.
fn kept_outcome(kept: BTreeSet<String>) -> Outcome {
    if kept.is_empty() {
        Outcome::Ok
    } else {
        Outcome::Undecoded(format!(
            "kept undecoded: {}",
            kept.into_iter().collect::<Vec<_>>().join(", ")
        ))
    }
}

/// A tree's key, then every branch of it.
fn tree_items(c: &mut Child, dir: &Directory, at: &str, full: &str) {
    let mut tree = None;
    c.item("key", full, || match dir.tree(at) {
        Ok(t) => {
            tree = Some(t);
            Outcome::Ok
        }
        Err(e) => refusal(&e),
    });
    let Some(tree) = tree else { return };
    let mut branches = Vec::new();
    for b in tree.branches() {
        all_branches(b, &mut branches);
    }
    // A branch is read by its name: a second branch of a name already read
    // cannot be reached.
    let mut names = BTreeSet::new();
    for b in branches {
        let name = b.unique_name().to_owned();
        let item = format!("{full}:{name} [{}]", b.class_name());
        if !names.insert(name.clone()) {
            c.item("branch", &item, || {
                Outcome::Refused("duplicate: a name another branch has".into())
            });
            continue;
        }
        c.item("branch", &item, || read_branch(&tree, &name));
    }
}

/// An `RNTuple`'s key, then every field of it, sub-fields included.
fn rntuple_items(c: &mut Child, dir: &Directory, at: &str, full: &str) {
    let mut nt = None;
    c.item("key", full, || match dir.rntuple(at) {
        Ok(t) => {
            nt = Some(t);
            Outcome::Ok
        }
        Err(e) => refusal(&e),
    });
    let Some(nt) = nt else { return };
    let mut fields = Vec::new();
    for f in nt.fields() {
        all_fields(f, &mut fields);
    }
    let paths: Vec<(String, String)> = fields
        .iter()
        .map(|f| (f.path(), f.type_name().to_owned()))
        .collect();
    for (p, ty) in paths {
        c.item("field", &format!("{full}:{p} [{ty}]"), || {
            read_field(&nt, &p)
        });
    }
}

fn child(path: &str) {
    let mut c = Child {
        file: None,
        seen: 0,
    };
    let mut file = None;
    c.item("file", "", || match File::open(path) {
        Ok(f) => {
            file = Some(f);
            Outcome::Ok
        }
        Err(e) => refusal(&e),
    });
    let Some(file) = file else { return };
    c.file = Some(file.clone());
    let mut dirs = Vec::new();
    c.item("walk", "/", || {
        let mut first = None;
        for d in file.root().walk() {
            match d {
                Ok(d) => dirs.push(d),
                Err(e) => {
                    first.get_or_insert(e);
                }
            }
        }
        first.map_or(Outcome::Ok, |e| refusal(&e))
    });
    for dir in dirs {
        let keys: Vec<(String, String, u16, bool)> = dir
            .keys()
            .map(|k| {
                (
                    k.name().to_owned(),
                    k.class_name().to_owned(),
                    k.cycle(),
                    k.is_directory(),
                )
            })
            .collect();
        for (name, class, cycle, is_dir) in keys {
            if is_dir {
                continue;
            }
            let at = format!("{name};{cycle}");
            let full = format!("{}/{at} [{class}]", dir.path().trim_end_matches('/'));
            match class.as_str() {
                "TTree" | "TNtuple" | "TNtupleD" => tree_items(&mut c, &dir, &at, &full),
                "ROOT::RNTuple" | "ROOT::Experimental::RNTuple" => {
                    rntuple_items(&mut c, &dir, &at, &full);
                }
                _ => c.item("key", &full, || match dir.get::<Value>(&at) {
                    Ok(v) => {
                        let mut kept = BTreeSet::new();
                        opaque(&v, &mut kept);
                        kept_outcome(kept)
                    }
                    Err(e) => refusal(&e),
                }),
            }
        }
    }
    if file.diagnostics_full() {
        c.item("file", "diagnostics", || {
            Outcome::Undecoded("diagnostics full: misreads from then on not seen".into())
        });
    }
}

// ---------------------------------------------------------------------------
// The parent: a process a file, watched.

/// One item's line in the results.
struct Item {
    file: String,
    kind: String,
    path: String,
    status: String,
    detail: String,
}

fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(default)
}

/// A process's resident memory, in MB.
fn rss_mb(pid: u32) -> Option<u64> {
    let out = Command::new("ps")
        .args(["-o", "rss=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    let kb: u64 = String::from_utf8_lossy(&out.stdout).trim().parse().ok()?;
    Some(kb / 1024)
}

/// The child's lines, gathered into items.
struct Lines<'a, F: Fn(&str, &str, &str, String) -> Item> {
    item: &'a F,
    /// The item begun and not yet ended: the one blamed if the child dies.
    current: Option<(String, String)>,
    diags: Vec<String>,
    items: Vec<Item>,
}

impl<F: Fn(&str, &str, &str, String) -> Item> Lines<'_, F> {
    fn handle(&mut self, line: &str) {
        let parts: Vec<&str> = line.splitn(5, '\t').collect();
        match parts.as_slice() {
            ["BEGIN", kind, at] => {
                self.current = Some(((*kind).to_owned(), (*at).to_owned()));
                self.diags.clear();
            }
            ["DIAG", _, _, d] => self.diags.push((*d).to_owned()),
            ["END", kind, at, status, detail] => {
                let mut detail = (*detail).to_owned();
                if !self.diags.is_empty() {
                    if !detail.is_empty() {
                        detail.push_str(" | ");
                    }
                    detail.push_str("diagnostics: ");
                    detail.push_str(&self.diags.join(" ; "));
                }
                self.items.push((self.item)(kind, at, status, detail));
                self.current = None;
                self.diags.clear();
            }
            _ => {}
        }
    }
}

/// Reads one file in a child process; its items.
fn measure(exe: &Path, path: &Path, shown: &str, timeout: Duration, mem_mb: u64) -> Vec<Item> {
    let item = |kind: &str, at: &str, status: &str, detail: String| Item {
        file: shown.to_owned(),
        kind: kind.to_owned(),
        path: at.to_owned(),
        status: status.to_owned(),
        detail,
    };
    let mut child = match Command::new(exe)
        .arg("--one")
        .arg(path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => return vec![item("file", "", "crashed", format!("cannot start: {e}"))],
    };
    let pid = child.id();
    let (tx, rx) = mpsc::channel::<String>();
    let stdout = child.stdout.take().expect("piped");
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    let stderr = child.stderr.take().expect("piped");
    let err_reader = std::thread::spawn(move || {
        let mut text = String::new();
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            if text.len() < 4000 {
                text.push_str(&line);
                text.push(' ');
            }
        }
        text
    });
    let start = Instant::now();
    let mut lines = Lines {
        item: &item,
        current: None,
        diags: Vec::new(),
        items: Vec::new(),
    };
    let mut killed = None;
    let mut last_poll = Instant::now();
    loop {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(line) => lines.handle(&line),
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        if last_poll.elapsed() >= Duration::from_millis(500) {
            last_poll = Instant::now();
            if start.elapsed() > timeout {
                killed = Some(("timeout", format!("past {}s", timeout.as_secs())));
            } else if let Some(mb) = rss_mb(pid).filter(|&mb| mb > mem_mb) {
                killed = Some(("memory", format!("{mb} MB > {mem_mb} MB")));
            }
            if killed.is_some() {
                let _ = child.kill();
                break;
            }
        }
    }
    let status = child.wait();
    while let Ok(line) = rx.try_recv() {
        lines.handle(&line);
    }
    let Lines {
        current, mut items, ..
    } = lines;
    let _ = reader.join();
    let stderr = err_reader.join().unwrap_or_default();
    let (status_word, detail) = match (killed, status) {
        (Some((word, why)), _) => (word, why),
        (None, Ok(s)) if s.success() => return items,
        (None, Ok(s)) => ("crashed", format!("{s}: {}", stderr.trim())),
        (None, Err(e)) => ("crashed", format!("wait: {e}")),
    };
    let (kind, at) = current.unwrap_or_else(|| ("file".to_owned(), "(after the last item)".into()));
    items.push(item(&kind, &at, status_word, detail));
    items
}

/// The `*.root` files under a path.
fn root_files(path: &Path, out: &mut Vec<PathBuf>) {
    if path.is_dir() {
        let mut entries: Vec<_> = std::fs::read_dir(path)
            .map(|d| d.filter_map(Result::ok).map(|e| e.path()).collect())
            .unwrap_or_default();
        entries.sort();
        for e in entries {
            root_files(&e, out);
        }
    } else if path.extension().is_some_and(|e| e == "root") {
        out.push(path.to_owned());
    }
}

/// An error message without what varies from item to item: names in
/// backquotes, and numbers.
fn reason(detail: &str) -> String {
    let first = detail.split(" | diagnostics").next().unwrap_or_default();
    let mut out = String::new();
    for (i, part) in first.split('`').enumerate() {
        out.push_str(if i % 2 == 0 { part } else { "…" });
    }
    let out = out
        .split(' ')
        .map(|w| {
            if w.chars().any(|c| c.is_ascii_digit()) && w.len() < 24 {
                "N"
            } else {
                w
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    out.chars().take(200).collect()
}

const STATUSES: [&str; 7] = [
    "ok",
    "refused",
    "undecoded",
    "panicked",
    "crashed",
    "timeout",
    "memory",
];

fn summary(items: &[Item], files: usize) -> bool {
    println!("\n## Totals ({files} files)\n");
    println!(
        "| kind | {} |\n|---|{}",
        STATUSES.join(" | "),
        "---|".repeat(STATUSES.len())
    );
    for kind in ["file", "walk", "key", "branch", "field"] {
        let mut counts = BTreeMap::new();
        for i in items.iter().filter(|i| i.kind == kind) {
            *counts.entry(i.status.as_str()).or_insert(0usize) += 1;
        }
        let row: Vec<String> = STATUSES
            .iter()
            .map(|s| counts.get(s).copied().unwrap_or(0).to_string())
            .collect();
        println!("| {kind} | {} |", row.join(" | "));
    }
    let clean_files: BTreeSet<&str> = {
        let mut bad = BTreeSet::new();
        for i in items.iter().filter(|i| i.status != "ok") {
            bad.insert(i.file.as_str());
        }
        let all: BTreeSet<&str> = items.iter().map(|i| i.file.as_str()).collect();
        all.difference(&bad).copied().collect()
    };
    println!(
        "\n{} files read with every item ok, {} with at least one item not ok",
        clean_files.len(),
        files - clean_files.len()
    );
    // Reasons, by how many files they hit.
    let mut reasons: BTreeMap<(String, String), (BTreeSet<&str>, usize, &Item)> = BTreeMap::new();
    for i in items.iter().filter(|i| i.status != "ok") {
        let key = (
            i.status.clone(),
            format!("{}: {}", i.kind, reason(&i.detail)),
        );
        let e = reasons.entry(key).or_insert((BTreeSet::new(), 0, i));
        e.0.insert(&i.file);
        e.1 += 1;
    }
    let mut reasons: Vec<_> = reasons.into_iter().collect();
    reasons.sort_by_key(|(_, (f, n, _))| (std::cmp::Reverse(f.len()), std::cmp::Reverse(*n)));
    println!("\n## Reasons, by files hit\n");
    for ((status, why), (files, n, example)) in &reasons {
        println!(
            "- **{status}** {why}\n  {} files, {n} items; e.g. {} {}\n  detail: {}",
            files.len(),
            example.file,
            example.path,
            example.detail.chars().take(400).collect::<String>()
        );
    }
    let mut diag: BTreeMap<String, BTreeSet<&str>> = BTreeMap::new();
    for i in items {
        if let Some((_, d)) = i.detail.split_once("diagnostics: ") {
            for d in d.split(" ; ") {
                diag.entry(reason(d)).or_default().insert(&i.file);
            }
        }
    }
    if !diag.is_empty() {
        println!("\n## Other diagnostics, by files hit\n");
        let mut diag: Vec<_> = diag.into_iter().collect();
        diag.sort_by_key(|(_, f)| std::cmp::Reverse(f.len()));
        for (d, f) in diag {
            println!("- {d} ({} files)", f.len());
        }
    }
    items
        .iter()
        .any(|i| matches!(i.status.as_str(), "panicked" | "crashed"))
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let [flag, path] = args.as_slice()
        && flag == "--one"
    {
        // Panics are caught and reported per item: not printed as well.
        std::panic::set_hook(Box::new(|_| {}));
        child(path);
        return ExitCode::SUCCESS;
    }
    let mut out_path = None;
    let mut paths = Vec::new();
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        if a == "--out" {
            out_path = it.next();
        } else {
            paths.push(PathBuf::from(a));
        }
    }
    if paths.is_empty() {
        eprintln!("usage: measure [--out FILE] PATH…");
        return ExitCode::FAILURE;
    }
    let mut files = Vec::new();
    for p in &paths {
        root_files(p, &mut files);
    }
    let exe = match std::env::current_exe() {
        Ok(e) => e,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    let timeout = Duration::from_secs(env_u64("MEASURE_TIMEOUT", 300));
    let mem_mb = env_u64("MEASURE_MEM_MB", 3000);
    let mut out = match out_path.map(|p| std::fs::File::create(&p).map_err(|e| format!("{p}: {e}")))
    {
        None => None,
        Some(Ok(f)) => Some(std::io::BufWriter::new(f)),
        Some(Err(e)) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    let mut items = Vec::new();
    for (n, f) in files.iter().enumerate() {
        let shown = f
            .file_name()
            .map_or_else(|| f.display().to_string(), |s| s.to_string_lossy().into());
        let start = Instant::now();
        let got = measure(&exe, f, &shown, timeout, mem_mb);
        let bad = got.iter().filter(|i| i.status != "ok").count();
        eprintln!(
            "[{}/{}] {shown}: {} items, {bad} not ok, {:.1}s",
            n + 1,
            files.len(),
            got.len(),
            start.elapsed().as_secs_f64()
        );
        if let Some(out) = &mut out {
            for i in &got {
                let _ = writeln!(
                    out,
                    "{}\t{}\t{}\t{}\t{}",
                    i.file, i.kind, i.path, i.status, i.detail
                );
            }
            let _ = out.flush();
        }
        items.extend(got);
    }
    if summary(&items, files.len()) {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}
