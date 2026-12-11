//! Reads everything in local ROOT files and says, item by item, what it
//! could not: every key decoded (as a [`Value`] where no typed reader
//! applies), every branch of every `TTree` and every field of every
//! `RNTuple` read in full; and the references of the first entries of
//! every tree that has a table of references (`TBranchRef`), followed.
//!
//! ```text
//! cargo run --release -p rhizoid-io --example measure -- \
//!     [--out FILE.tsv] [--allow FILE] [--write-allow FILE] PATH…
//! ```
//!
//! A path is a file, read whatever its name, or a directory, searched for
//! `*.root` (symbolic links to directories are not followed). A file is
//! named by its path relative to the path given (with that path's last
//! component in front when several are given). Each file is read in a
//! process of its own, which stops past `MEASURE_TIMEOUT` seconds (300 by
//! default) or `MEASURE_MEM_MB` of resident memory (3000), watched from
//! inside and from outside: one file that hangs, crashes or eats memory
//! does not stop the others, the item it was at is blamed, and the rest of
//! the file is read in a new process (at most three times a file).
//!
//! A tree's references are an item of kind `references`, after its
//! branches, at the tree's path (its key item's, told apart by the kind):
//! [`Tree::references`] of each of its first `MEASURE_REF_ENTRIES` entries
//! (100 by default), refused if one of them fails. A friend tree that could
//! not be reached
//! ([`References::not_searched`](rhizoid_io::References::not_searched)
//! with `NotFound`, `PermissionDenied` or `Unsupported`: often its file is
//! not with the tree's) is not a failure: the item is `noted`, with why. A
//! friend that was reached and failed otherwise (a damaged table) is
//! refused. Misreads in a friend's objects are raised on the friend's file,
//! which this tool does not watch: they are not seen.
//!
//! Every item ends as one of
//! - `ok`;
//! - `noted`: read, with something to know that is not a failure (listed
//!   apart in the summary);
//! - `refused`: an error, with its kind and message;
//! - `undecoded`: read, with objects kept as their bytes or misread (an
//!   object that did not end where its byte count says);
//! - `skipped`: a branch that holds none of its tree's entries (switched
//!   off when the tree was copied);
//! - `unreachable`: a branch whose name another branch has;
//! - `panicked`: a panic, caught (always a bug), with where it was;
//! - `crashed`, `timeout`, `memory`: the process died, ran past its time or
//!   past its memory, at that item.
//!
//! The other diagnostics an item raised are listed with it. `--out` writes
//! every item as a line `file TAB kind TAB path TAB status TAB detail`, and
//! a line of kind `run` a file with its time and peak memory; the summary
//! goes to standard output.
//!
//! `--allow FILE` lists the items that may be not ok, a line
//! `file TAB kind TAB path TAB status` each (`#` starts a comment): any
//! other item not ok fails the run, and the listed ones now ok are named,
//! to be removed. `--write-allow FILE` writes such a list of this run's
//! items. Without `--allow`, the run fails when an item panicked, crashed,
//! timed out or ran out of memory; a panic or a crash fails it whatever the
//! list says.

#![expect(clippy::print_stdout, clippy::print_stderr, reason = "an example")]

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rhizoid_io::columnar::Column;
use rhizoid_io::ntuple::Field;
use rhizoid_io::tree::Branch;
use rhizoid_io::{Directory, DynObject, File, RNTuple, ReadOptions, Tree, Value};

/// The child's exit codes when it stops itself.
const MEMORY_EXIT: i32 = 86;
const TIMEOUT_EXIT: i32 = 87;
const ORPHAN_EXIT: i32 = 88;

/// How many times a file's process is started again past a dead one.
const MAX_RESTARTS: usize = 3;

/// The diagnostics of an item written out; more are counted.
const MAX_DIAGS: usize = 5;

/// The lines of the "Other diagnostics" section of the summary.
const MAX_DIAG_LINES: usize = 50;

/// The entries of a tree whose references are followed, by default.
const REF_ENTRIES: u64 = 100;

/// What a misread object's diagnostic says (`streamer/frame.rs`).
const MISREAD: &str = "byte count mismatch";

fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(default)
}

/// A process's resident memory, in MB: from `/proc` on Linux, else `ps`.
fn rss_mb(pid: u32) -> Option<u64> {
    if let Ok(status) = std::fs::read_to_string(format!("/proc/{pid}/status")) {
        let kb: u64 = status
            .lines()
            .find_map(|l| l.strip_prefix("VmRSS:"))?
            .split_whitespace()
            .next()?
            .parse()
            .ok()?;
        return Some(kb / 1024);
    }
    let out = Command::new("ps")
        .args(["-o", "rss=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    let kb: u64 = String::from_utf8_lossy(&out.stdout).trim().parse().ok()?;
    Some(kb / 1024)
}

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
#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    Ok,
    Noted(String),
    Refused(String),
    Undecoded(String),
    Skipped(String),
    Unreachable(String),
}

/// An error, refused as `Kind: first line`.
fn refusal(e: &rhizoid_io::Error) -> Outcome {
    Outcome::Refused(first_line(e))
}

/// An error as `Kind: first line`.
fn first_line(e: &rhizoid_io::Error) -> String {
    let text = e.to_string();
    format!(
        "{:?}: {}",
        e.kind(),
        text.lines().next().unwrap_or_default()
    )
}

/// Whether an item of `kind` only reads: one measured by an earlier
/// process is not read again, and the file goes on in a new process past
/// one that killed its process.
fn reads_only(kind: &str) -> bool {
    matches!(kind, "branch" | "field" | "references")
}

/// The classes of the objects kept undecoded in a value.
fn opaque(v: &Value, out: &mut BTreeSet<String>) {
    match v {
        // A reference to an object of the same key is a `Value::Ref`.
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

/// Where the last panic was, for the item it ends.
static PANIC_AT: Mutex<Option<String>> = Mutex::new(None);

/// Reads one file, writing a `BEGIN` line before each item and an `END`
/// line after it, and `DIAG` lines for the diagnostics it raised.
struct Reader {
    path: String,
    file: Option<File>,
    seen: usize,
    /// Items begun, counted from 0.
    count: usize,
    /// Items already measured by an earlier process: those that read
    /// branches and fields are not read again, the others are read for
    /// what they open but not written.
    skip: usize,
}

/// How the files measured are read: any file, its objects as deep as they
/// nest (geometries), on threads of rhizoid's own.
fn options() -> ReadOptions {
    ReadOptions::new().deep_threads(true)
}

impl Reader {
    /// Opens the file again: its diagnostics start from none, so that the
    /// misreads of what follows are all seen.
    fn reopen(&mut self) -> Option<File> {
        let file = File::open(&self.path, options()).ok()?;
        self.file = Some(file.clone());
        self.seen = 0;
        Some(file)
    }

    fn item(&mut self, kind: &str, path: &str, read: impl FnOnce() -> Outcome) {
        let index = self.count;
        self.count += 1;
        if index < self.skip {
            if !reads_only(kind) {
                drop(catch_unwind(AssertUnwindSafe(read)));
            }
            if let Some(file) = &self.file {
                self.seen = file.diagnostics().len();
            }
            return;
        }
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "BEGIN\t{kind}\t{}", clean(path));
        let _ = out.flush();
        drop(out);
        let outcome = catch_unwind(AssertUnwindSafe(read));
        // An object that did not end at its byte count was misread, though
        // it read: undecoded, whatever else.
        let mut misread = Vec::new();
        let mut diags = Vec::new();
        let mut full = false;
        if let Some(file) = &self.file {
            let all = file.diagnostics();
            for d in all.iter().skip(self.seen) {
                if d.message().contains(MISREAD) {
                    misread.push(d.message().to_owned());
                } else {
                    diags.push(format!("{:?}: {}", d.kind(), d.message()));
                }
            }
            self.seen = all.len();
            full = file.diagnostics_full();
        }
        let (status, mut detail) = match outcome {
            Err(p) => {
                let message = p
                    .downcast_ref::<String>()
                    .cloned()
                    .or_else(|| p.downcast_ref::<&str>().map(|s| (*s).to_owned()))
                    .unwrap_or_default();
                let at = PANIC_AT
                    .lock()
                    .ok()
                    .and_then(|mut a| a.take())
                    .unwrap_or_default();
                ("panicked", format!("{message} (at {at})"))
            }
            Ok(Outcome::Refused(m)) => ("refused", m),
            Ok(Outcome::Undecoded(m)) => ("undecoded", m),
            Ok(Outcome::Skipped(m)) => ("skipped", m),
            Ok(Outcome::Unreachable(m)) => ("unreachable", m),
            Ok(Outcome::Ok | Outcome::Noted(_)) if !misread.is_empty() => (
                "undecoded",
                format!("misread: {}", misread.first().cloned().unwrap_or_default()),
            ),
            Ok(Outcome::Ok) if full => (
                "undecoded",
                "diagnostics full: misreads of this item may not be seen".to_owned(),
            ),
            Ok(Outcome::Noted(m)) if full => (
                "undecoded",
                format!("diagnostics full: misreads of this item may not be seen; {m}"),
            ),
            Ok(Outcome::Noted(m)) => ("noted", m),
            Ok(Outcome::Ok) => ("ok", String::new()),
        };
        if full {
            // The next items start from a file with no diagnostics.
            self.reopen();
            if !matches!(status, "undecoded" | "ok" | "noted") {
                detail.push_str(" (diagnostics full)");
            }
        }
        let mut out = std::io::stdout().lock();
        for d in diags.iter().take(MAX_DIAGS) {
            let _ = writeln!(out, "DIAG\t{kind}\t{}\t{}", clean(path), clean(d));
        }
        if diags.len() > MAX_DIAGS {
            let more = format!("(+{} more)", diags.len() - MAX_DIAGS);
            let _ = writeln!(out, "DIAG\t{kind}\t{}\t{more}", clean(path));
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

/// Whether a column holds only numbers and strings, at any depth: read
/// as values, it would show nothing kept undecoded.
fn plain(c: &Column) -> bool {
    match c {
        Column::Objects(_) => false,
        Column::List { items, .. } | Column::Array { items, .. } => plain(items),
        Column::Struct { fields, .. } => fields.iter().all(|(_, c)| plain(c)),
        Column::Union { alternatives, .. } => alternatives.iter().all(plain),
        _ => true,
    }
}

/// A column read in two ways, as `survey` does: as it reads, and as
/// values; read if either reads, undecoded as the values show it. The
/// values, a heavy form (a `Value` an entry and more), are read a slice of
/// entries at a time, and not at all for a column of numbers and strings.
fn read_both(
    entries: u64,
    typed: impl FnOnce() -> rhizoid_io::Result<Column>,
    values: impl Fn(std::ops::Range<u64>) -> rhizoid_io::Result<Vec<Value>>,
) -> Outcome {
    let typed = typed().map(|column| {
        let mut kept = BTreeSet::new();
        opaque_column(&column, &mut kept);
        (kept, plain(&column))
    });
    if let Ok((kept, true)) = typed {
        return kept_outcome(kept);
    }
    let chunk = (entries / 50).clamp(100, 100_000);
    let mut kept = BTreeSet::new();
    let mut start = 0;
    let values = loop {
        if start >= entries {
            break Ok(());
        }
        let end = entries.min(start + chunk);
        match values(start..end) {
            Ok(values) => values.iter().for_each(|v| opaque(v, &mut kept)),
            Err(e) => break Err(e),
        }
        start = end;
    };
    match (typed, values) {
        (_, Ok(())) => kept_outcome(kept),
        (Ok((kept, _)), Err(_)) => kept_outcome(kept),
        (Err(e), Err(_)) => refusal(&e),
    }
}

/// `dir/name;cycle [class]`, without a leading `/`.
fn item_path(dir: &str, at: &str, class: &str) -> String {
    let dir = dir.trim_matches('/');
    if dir.is_empty() {
        format!("{at} [{class}]")
    } else {
        format!("{dir}/{at} [{class}]")
    }
}

/// The directory at `path` of a file.
fn directory(file: &File, path: &str) -> rhizoid_io::Result<Directory> {
    let path = path.trim_matches('/');
    if path.is_empty() {
        Ok(file.root())
    } else {
        file.root().subdir(path)
    }
}

/// A tree's key, then every branch of it.
fn tree_items(c: &mut Reader, dir: &str, at: &str, full: &str) {
    let mut tree = None;
    let file = c.reopen();
    c.item("key", full, || {
        let Some(file) = file else {
            return Outcome::Refused("the file does not open again".into());
        };
        match directory(&file, dir).and_then(|d| d.tree(at)) {
            Ok(t) => {
                tree = Some(t);
                Outcome::Ok
            }
            Err(e) => refusal(&e),
        }
    });
    let Some(tree) = tree else { return };
    let mut branches = Vec::new();
    for b in tree.branches() {
        all_branches(b, &mut branches);
    }
    let mut names = BTreeSet::new();
    for b in branches {
        let name = b.unique_name().to_owned();
        let item = format!("{full}:{name} [{}]", b.class_name());
        if !names.insert(name.clone()) {
            c.item("branch", &item, || {
                Outcome::Unreachable("another branch has its name".into())
            });
        } else if tree.holds_none_of(b) {
            c.item("branch", &item, || {
                Outcome::Skipped("switched off: holds none of the tree's entries".into())
            });
        } else {
            c.item("branch", &item, || {
                read_both(
                    tree.len(),
                    || tree.read(&name, ..),
                    |r| tree.column::<Value>(&name).and_then(|c| c.read(r)),
                )
            });
        }
    }
    if tree.has_reference_table() {
        let entries = env_u64("MEASURE_REF_ENTRIES", REF_ENTRIES);
        c.item("references", full, || follow_references(&tree, entries));
    }
}

/// Whether a friend tree that could not be searched was not reached (its
/// file or its tree not there, or its place not allowed): a note, not a
/// failure.
fn unreached(e: &rhizoid_io::Error) -> bool {
    use rhizoid_io::ErrorKind;
    matches!(
        e.kind(),
        ErrorKind::NotFound | ErrorKind::PermissionDenied | ErrorKind::Unsupported
    )
}

/// The references of the tree's first `entries` entries, followed
/// ([`Tree::references`]): refused if an entry fails, or a friend tree
/// reached fails, saying the first and how many entries; noted if a friend
/// tree could not be reached, saying why (once a reason).
fn follow_references(tree: &Tree, entries: u64) -> Outcome {
    let entries = tree.len().min(entries);
    let mut failed = 0_u64;
    let mut first = None;
    let mut not_searched = BTreeSet::new();
    for entry in 0..entries {
        match tree.references(entry) {
            Ok(refs) => {
                let mut friend_failed = None;
                for e in refs.not_searched() {
                    if unreached(e) {
                        not_searched.insert(first_line(e));
                    } else {
                        friend_failed.get_or_insert_with(|| first_line(e));
                    }
                }
                if let Some(why) = friend_failed {
                    failed += 1;
                    first.get_or_insert((entry, why));
                }
            }
            Err(e) => {
                failed += 1;
                first.get_or_insert((entry, first_line(&e)));
            }
        }
    }
    if let Some((entry, why)) = first {
        return Outcome::Refused(format!(
            "{why} (entry {entry}; {failed} of the first {entries} entries fail)"
        ));
    }
    if not_searched.is_empty() {
        Outcome::Ok
    } else {
        Outcome::Noted(format!(
            "friend not searched: {}",
            not_searched.into_iter().collect::<Vec<_>>().join(" ; ")
        ))
    }
}

/// An `RNTuple`'s key, then every field of it, sub-fields included.
fn rntuple_items(c: &mut Reader, dir: &str, at: &str, full: &str) {
    let mut nt: Option<RNTuple> = None;
    let file = c.reopen();
    c.item("key", full, || {
        let Some(file) = file else {
            return Outcome::Refused("the file does not open again".into());
        };
        match directory(&file, dir).and_then(|d| d.rntuple(at)) {
            Ok(t) => {
                nt = Some(t);
                Outcome::Ok
            }
            Err(e) => refusal(&e),
        }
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
            read_both(
                nt.len(),
                || nt.read(&p, ..),
                |r| nt.column::<Value>(&p).and_then(|c| c.read(r)),
            )
        });
    }
}

/// Stops this process past its memory or its time, or when the parent is
/// gone (its end of standard input closed).
fn watch_self() {
    let limit = env_u64("MEASURE_MEM_MB", 3000);
    let timeout = Duration::from_secs(env_u64("MEASURE_TIMEOUT", 300));
    let start = Instant::now();
    std::thread::spawn(move || {
        let mut sink = Vec::new();
        let _ = std::io::stdin().read_to_end(&mut sink);
        std::process::exit(ORPHAN_EXIT);
    });
    std::thread::spawn(move || {
        let pid = std::process::id();
        // `/proc` is cheap; `ps` is a process.
        let every = if Path::new("/proc/self/status").exists() {
            Duration::from_millis(50)
        } else {
            Duration::from_millis(200)
        };
        loop {
            if rss_mb(pid).is_some_and(|mb| mb > limit) {
                let _ = writeln!(std::io::stderr(), "memory: past {limit} MB");
                std::process::exit(MEMORY_EXIT);
            }
            if start.elapsed() > timeout {
                std::process::exit(TIMEOUT_EXIT);
            }
            std::thread::sleep(every);
        }
    });
}

fn child(path: &str, skip: usize) {
    watch_self();
    let mut c = Reader {
        path: path.to_owned(),
        file: None,
        seen: 0,
        count: 0,
        skip,
    };
    let mut file = None;
    c.item("file", "", || match File::open(path, options()) {
        Ok(f) => {
            file = Some(f);
            Outcome::Ok
        }
        Err(e) => refusal(&e),
    });
    let Some(file) = file else { return };
    c.file = Some(file.clone());
    let mut dirs = Vec::new();
    c.item("walk", "", || {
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
        let dir_path = dir.path().to_owned();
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
            let full = item_path(&dir_path, &at, &class);
            match class.as_str() {
                "TTree" | "TNtuple" | "TNtupleD" => tree_items(&mut c, &dir_path, &at, &full),
                "ROOT::RNTuple" | "ROOT::Experimental::RNTuple" => {
                    rntuple_items(&mut c, &dir_path, &at, &full);
                }
                _ => {
                    let file = c.file.clone();
                    c.item("key", &full, || {
                        let Some(file) = file else {
                            return Outcome::Refused("the file does not open again".into());
                        };
                        match directory(&file, &dir_path).and_then(|d| d.get::<Value>(&at)) {
                            Ok(v) => {
                                let mut kept = BTreeSet::new();
                                opaque(&v, &mut kept);
                                kept_outcome(kept)
                            }
                            Err(e) => refusal(&e),
                        }
                    });
                }
            }
        }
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

/// The child's lines, gathered into items.
struct Lines {
    file: String,
    /// The item begun and not yet ended: the one blamed if the child dies.
    current: Option<(String, String)>,
    /// Items begun, this process and those before it.
    begun: usize,
    diags: Vec<String>,
    items: Vec<Item>,
}

impl Lines {
    fn handle(&mut self, line: &str) {
        let parts: Vec<&str> = line.splitn(5, '\t').collect();
        match parts.as_slice() {
            ["BEGIN", kind, at] => {
                self.current = Some(((*kind).to_owned(), (*at).to_owned()));
                self.begun += 1;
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
                self.push(kind, at, status, detail);
                self.current = None;
                self.diags.clear();
            }
            _ => {}
        }
    }

    fn push(&mut self, kind: &str, at: &str, status: &str, detail: String) {
        self.items.push(Item {
            file: self.file.clone(),
            kind: kind.to_owned(),
            path: at.to_owned(),
            status: status.to_owned(),
            detail,
        });
    }
}

/// The lines of a stream, read as bytes and kept lossily.
fn lines_of(stream: impl Read + Send + 'static) -> Receiver<String> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut r = BufReader::new(stream);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match r.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let line = String::from_utf8_lossy(&buf)
                        .trim_end_matches(['\n', '\r'])
                        .to_owned();
                    if tx.send(line).is_err() {
                        break;
                    }
                }
            }
        }
    });
    rx
}

/// The last few KB of a stream, drained to its end.
fn tail_of(stream: impl Read + Send + 'static) -> Arc<Mutex<String>> {
    let text = Arc::new(Mutex::new(String::new()));
    let keep = Arc::clone(&text);
    std::thread::spawn(move || {
        let mut r = BufReader::new(stream);
        let mut buf = [0_u8; 4096];
        while let Ok(n) = r.read(&mut buf) {
            if n == 0 {
                break;
            }
            if let (Ok(mut t), Some(bytes)) = (keep.lock(), buf.get(..n)) {
                t.push_str(&String::from_utf8_lossy(bytes));
                if t.len() > 8000 {
                    let cut = t.len() - 4000;
                    let cut = (cut..t.len()).find(|&i| t.is_char_boundary(i)).unwrap_or(0);
                    t.replace_range(..cut, "");
                }
            }
        }
    });
    text
}

/// How a child ended: by itself, or stopped.
struct Ended {
    status: Option<ExitStatus>,
    killed: Option<(&'static str, String)>,
    peak_mb: u64,
}

/// Waits for a child, gathering its lines, within its limits.
fn watch(child: &mut Child, lines: &mut Lines, timeout: Duration, mem_mb: u64) -> Ended {
    let rx = lines_of(child.stdout.take().expect("piped"));
    let start = Instant::now();
    let mut peak_mb = 0;
    let mut last_poll = Instant::now();
    let mut open = true;
    loop {
        if open {
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(line) => lines.handle(&line),
                Err(mpsc::RecvTimeoutError::Disconnected) => open = false,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        } else {
            std::thread::sleep(Duration::from_millis(20));
        }
        if !open && let Ok(Some(status)) = child.try_wait() {
            return Ended {
                status: Some(status),
                killed: None,
                peak_mb,
            };
        }
        if last_poll.elapsed() < Duration::from_millis(100) {
            continue;
        }
        last_poll = Instant::now();
        let mb = rss_mb(child.id()).unwrap_or(0);
        peak_mb = peak_mb.max(mb);
        let killed = if start.elapsed() > timeout + Duration::from_secs(5) {
            Some(("timeout", format!("past {}s", timeout.as_secs())))
        } else if mb > mem_mb {
            Some(("memory", format!("{mb} MB > {mem_mb} MB")))
        } else {
            None
        };
        if killed.is_some() {
            let _ = child.kill();
            let status = child.wait().ok();
            while let Ok(line) = rx.try_recv() {
                lines.handle(&line);
            }
            return Ended {
                status,
                killed,
                peak_mb,
            };
        }
    }
}

/// What a dead child's end says: its status word and why.
fn death(
    status: Option<ExitStatus>,
    stderr: &str,
    mem_mb: u64,
    timeout: Duration,
) -> (&'static str, String) {
    let stderr = stderr.trim();
    let Some(status) = status else {
        return ("crashed", format!("wait failed: {stderr}"));
    };
    match status.code() {
        Some(MEMORY_EXIT) => return ("memory", format!("past {mem_mb} MB (stopped itself)")),
        Some(TIMEOUT_EXIT) => {
            return (
                "timeout",
                format!("past {}s (stopped itself)", timeout.as_secs()),
            );
        }
        _ => {}
    }
    if stderr.contains("memory allocation of") {
        return ("memory", stderr.to_owned());
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        // Killed by none of us: the system, out of memory.
        if status.signal() == Some(9) {
            return ("memory", format!("killed (SIGKILL): {stderr}"));
        }
    }
    ("crashed", format!("{status}: {stderr}"))
}

/// Reads one file in child processes; its items, then its `run` line.
fn measure(exe: &Path, path: &Path, shown: &str, timeout: Duration, mem_mb: u64) -> Vec<Item> {
    let start = Instant::now();
    let mut lines = Lines {
        file: shown.to_owned(),
        current: None,
        begun: 0,
        diags: Vec::new(),
        items: Vec::new(),
    };
    let mut peak = 0;
    let mut restarts = 0;
    loop {
        let spawned = Command::new(exe)
            .arg("--one")
            .arg(path)
            .arg(lines.begun.to_string())
            .env("MEASURE_TIMEOUT", timeout.as_secs().to_string())
            .env("MEASURE_MEM_MB", mem_mb.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();
        let mut child = match spawned {
            Ok(c) => c,
            Err(e) => {
                lines.push("file", "", "crashed", format!("cannot start: {e}"));
                break;
            }
        };
        // Held open while the child runs: closed, it tells the child the
        // parent is gone.
        let stdin = child.stdin.take();
        let stderr = tail_of(child.stderr.take().expect("piped"));
        let ended = watch(&mut child, &mut lines, timeout, mem_mb);
        drop(stdin);
        peak = peak.max(ended.peak_mb);
        // The last of standard error.
        std::thread::sleep(Duration::from_millis(20));
        let stderr = stderr.lock().map(|s| s.clone()).unwrap_or_default();
        let (word, why) = match ended.killed {
            Some(k) => k,
            None if ended.status.is_some_and(|s| s.success()) => break,
            None => death(ended.status, &stderr, mem_mb, timeout),
        };
        let Some((kind, at)) = lines.current.take() else {
            lines.push("file", "(after the last item)", word, why);
            break;
        };
        lines.push(&kind, &at, word, why);
        // The rest of the file, in a new process: past an item that only
        // reads, not past one others need.
        if !reads_only(&kind) || restarts == MAX_RESTARTS {
            break;
        }
        restarts += 1;
    }
    let detail = format!(
        "time={:.2}s peak_rss={peak}MB restarts={restarts}",
        start.elapsed().as_secs_f64()
    );
    lines.push("run", "", "info", detail);
    lines.items
}

/// The `*.root` files under a directory; symbolic links to directories
/// are not followed.
fn root_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .map(|d| d.filter_map(Result::ok).collect())
        .unwrap_or_default();
    entries.sort_by_key(std::fs::DirEntry::path);
    for e in entries {
        let Ok(t) = e.file_type() else { continue };
        let path = e.path();
        if t.is_dir() {
            root_files(&path, out);
        } else if path.extension().is_some_and(|x| x == "root") && path.is_file() {
            out.push(path);
        }
    }
}

/// A message without what varies from item to item: names in backquotes,
/// and numbers that are not part of a name (`TH1F`, `JDAQHit*` stay).
fn reason(detail: &str) -> String {
    let first = detail.split(" | diagnostics").next().unwrap_or_default();
    let mut unquoted = String::new();
    for (i, part) in first.split('`').enumerate() {
        unquoted.push_str(if i % 2 == 0 { part } else { "…" });
    }
    let mut out = String::new();
    let mut prev: Option<char> = None;
    let mut chars = unquoted.chars().peekable();
    while let Some(c) = chars.next() {
        let in_name = prev.is_some_and(|p| p.is_alphanumeric() || p == '_' || p == ':');
        if c.is_ascii_digit() && !in_name {
            while chars
                .peek()
                .is_some_and(|n| n.is_ascii_hexdigit() || matches!(n, '.' | 'x'))
            {
                chars.next();
            }
            out.push('N');
            prev = Some('N');
        } else {
            out.push(c);
            prev = Some(c);
        }
    }
    out.chars().take(200).collect()
}

const STATUSES: [&str; 10] = [
    "ok",
    "noted",
    "refused",
    "undecoded",
    "skipped",
    "unreachable",
    "panicked",
    "crashed",
    "timeout",
    "memory",
];

/// Statuses that are not a failure of the file's reading.
fn fine(status: &str) -> bool {
    matches!(status, "ok" | "noted" | "skipped" | "info")
}

fn summary(items: &[Item], files: usize) {
    println!("\n## Totals ({files} files)\n");
    println!(
        "| kind | {} |\n|---|{}",
        STATUSES.join(" | "),
        "---|".repeat(STATUSES.len())
    );
    for kind in ["file", "walk", "key", "branch", "field", "references"] {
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
    let bad: BTreeSet<&str> = items
        .iter()
        .filter(|i| !fine(&i.status))
        .map(|i| i.file.as_str())
        .collect();
    println!(
        "\n{} files read with every item ok, {} with at least one item not ok",
        files - bad.len(),
        bad.len()
    );
    // Reasons, by how many files they hit.
    let mut reasons: BTreeMap<(String, String), (BTreeSet<&str>, usize, &Item)> = BTreeMap::new();
    for i in items.iter().filter(|i| !fine(&i.status)) {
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
    // Notes, which are not failures, by how many files they hit.
    let mut notes: BTreeMap<String, BTreeSet<&str>> = BTreeMap::new();
    for i in items.iter().filter(|i| i.status == "noted") {
        notes
            .entry(format!("{}: {}", i.kind, reason(&i.detail)))
            .or_default()
            .insert(&i.file);
    }
    if !notes.is_empty() {
        println!("\n## Notes (not failures), by files hit\n");
        let total = notes.len();
        let mut notes: Vec<_> = notes.into_iter().collect();
        notes.sort_by_key(|(_, f)| std::cmp::Reverse(f.len()));
        for (n, f) in notes.iter().take(MAX_DIAG_LINES) {
            println!("- {n} ({} files)", f.len());
        }
        if total > MAX_DIAG_LINES {
            println!("- … and {} more", total - MAX_DIAG_LINES);
        }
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
        let total = diag.len();
        let mut diag: Vec<_> = diag.into_iter().collect();
        diag.sort_by_key(|(_, f)| std::cmp::Reverse(f.len()));
        for (d, f) in diag.iter().take(MAX_DIAG_LINES) {
            println!("- {d} ({} files)", f.len());
        }
        if total > MAX_DIAG_LINES {
            println!("- … and {} more", total - MAX_DIAG_LINES);
        }
    }
}

/// An allow list: `file TAB kind TAB path TAB status` lines.
fn read_allow(path: &str) -> Result<BTreeSet<[String; 4]>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    let mut out = BTreeSet::new();
    for line in text.lines() {
        if line.starts_with('#') || line.trim().is_empty() {
            continue;
        }
        let parts: Vec<&str> = line.split('\t').collect();
        let [file, kind, at, status] = parts.as_slice() else {
            return Err(format!(
                "{path}: not `file TAB kind TAB path TAB status`: {line}"
            ));
        };
        out.insert([
            (*file).into(),
            (*kind).into(),
            (*at).into(),
            (*status).into(),
        ]);
    }
    Ok(out)
}

fn write_allow(path: &str, items: &[Item]) -> std::io::Result<()> {
    let mut out = std::io::BufWriter::new(std::fs::File::create(path)?);
    writeln!(
        out,
        "# The items examples/measure.rs may find not ok: file, kind, path, status.\n\
         # Made with --write-allow; a line no longer needed is named by a run."
    )?;
    for i in items.iter().filter(|i| !fine(&i.status)) {
        writeln!(out, "{}\t{}\t{}\t{}", i.file, i.kind, i.path, i.status)?;
    }
    out.flush()
}

/// Whether the run passes: against the allow list if given, else with no
/// item that panicked, crashed, timed out or ran out of memory.
fn verdict(items: &[Item], allow: Option<&BTreeSet<[String; 4]>>) -> bool {
    let bugs = items
        .iter()
        .filter(|i| matches!(i.status.as_str(), "panicked" | "crashed"))
        .count();
    let Some(allow) = allow else {
        let stopped = items
            .iter()
            .filter(|i| matches!(i.status.as_str(), "timeout" | "memory"))
            .count();
        if bugs + stopped > 0 {
            println!(
                "\nFAILED: {bugs} items panicked or crashed, {stopped} timed out or ran out of memory"
            );
        }
        return bugs + stopped == 0;
    };
    let mut seen = BTreeSet::new();
    let mut worse = Vec::new();
    for i in items.iter().filter(|i| !fine(&i.status)) {
        let key = [
            i.file.clone(),
            i.kind.clone(),
            i.path.clone(),
            i.status.clone(),
        ];
        if allow.contains(&key) {
            seen.insert(key);
        } else {
            worse.push(i);
        }
    }
    if !worse.is_empty() {
        println!("\n## WORSE than the list allows: {} items\n", worse.len());
        for i in &worse {
            println!(
                "- {}\t{}\t{}\t{}: {}",
                i.file, i.kind, i.path, i.status, i.detail
            );
        }
    }
    let better: Vec<_> = allow.difference(&seen).collect();
    if !better.is_empty() {
        println!("\n## Better than the list allows: remove these lines\n");
        for [file, kind, at, status] in &better {
            println!("{file}\t{kind}\t{at}\t{status}");
        }
    }
    if bugs > 0 {
        println!("\nFAILED: {bugs} items panicked or crashed (never allowed)");
    }
    worse.is_empty() && bugs == 0
}

/// The arguments of a run.
#[derive(Default)]
struct Args {
    out: Option<String>,
    allow: Option<String>,
    write_allow: Option<String>,
    paths: Vec<PathBuf>,
}

fn parse(args: Vec<String>) -> Result<Args, String> {
    let mut a = Args::default();
    let mut it = args.into_iter();
    while let Some(arg) = it.next() {
        let mut value = || it.next().ok_or_else(|| format!("{arg} needs a value"));
        match arg.as_str() {
            "--out" => a.out = Some(value()?),
            "--allow" => a.allow = Some(value()?),
            "--write-allow" => a.write_allow = Some(value()?),
            _ => a.paths.push(PathBuf::from(arg)),
        }
    }
    if a.paths.is_empty() {
        return Err("usage: measure [--out FILE] [--allow FILE] [--write-allow FILE] PATH…".into());
    }
    Ok(a)
}

/// The files to read, each with the name it is shown by.
fn files_of(paths: &[PathBuf]) -> Vec<(PathBuf, String)> {
    let mut files = Vec::new();
    for p in paths {
        let prefix = if paths.len() > 1 {
            p.file_name()
                .map(|n| format!("{}/", n.to_string_lossy()))
                .unwrap_or_default()
        } else {
            String::new()
        };
        if p.is_dir() {
            let mut found = Vec::new();
            root_files(p, &mut found);
            for f in found {
                let rel = f
                    .strip_prefix(p)
                    .unwrap_or(&f)
                    .to_string_lossy()
                    .into_owned();
                files.push((f, format!("{prefix}{rel}")));
            }
        } else {
            // Named: read whatever its name.
            let name = p
                .file_name()
                .map_or_else(|| p.display().to_string(), |s| s.to_string_lossy().into());
            files.push((p.clone(), name));
        }
    }
    files
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let [flag, path, skip] = args.as_slice()
        && flag == "--one"
    {
        // Panics are caught and reported per item, with where they were.
        std::panic::set_hook(Box::new(|info| {
            if let (Ok(mut at), Some(l)) = (PANIC_AT.lock(), info.location()) {
                *at = Some(format!("{}:{}:{}", l.file(), l.line(), l.column()));
            }
        }));
        child(path, skip.parse().unwrap_or(0));
        return ExitCode::SUCCESS;
    }
    let args = match parse(args) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    let files = files_of(&args.paths);
    if files.is_empty() {
        eprintln!("no .root file found");
        return ExitCode::FAILURE;
    }
    let allow = match args.allow.as_deref().map(read_allow).transpose() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    let exe = match std::env::current_exe() {
        Ok(e) => e,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    let timeout = Duration::from_secs(env_u64("MEASURE_TIMEOUT", 300));
    let mem_mb = env_u64("MEASURE_MEM_MB", 3000);
    let mut out = match args.out.as_deref().map(std::fs::File::create).transpose() {
        Ok(f) => f.map(std::io::BufWriter::new),
        Err(e) => {
            eprintln!("{}: {e}", args.out.unwrap_or_default());
            return ExitCode::FAILURE;
        }
    };
    let mut items = Vec::new();
    for (n, (f, shown)) in files.iter().enumerate() {
        let got = measure(&exe, f, shown, timeout, mem_mb);
        let bad = got.iter().filter(|i| !fine(&i.status)).count();
        let run = got.last().map(|i| i.detail.as_str()).unwrap_or_default();
        eprintln!(
            "[{}/{}] {shown}: {} items, {bad} not ok, {run}",
            n + 1,
            files.len(),
            got.len() - 1,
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
    summary(&items, files.len());
    if let Some(path) = &args.write_allow
        && let Err(e) = write_allow(path, &items)
    {
        eprintln!("{path}: {e}");
        return ExitCode::FAILURE;
    }
    if verdict(&items, allow.as_ref()) {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("data")
            .join(format!("{name}.root"))
    }

    /// A directory of its own, removed when dropped, even past a failure.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("measure-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).expect("dir");
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).ok();
        }
    }

    fn tree_of(path: &Path) -> Tree {
        File::open(path, ReadOptions::new())
            .expect("open")
            .tree("t")
            .expect("t")
    }

    /// The references of a tree with a table are followed, its friends'
    /// tables included; the item only reads.
    #[test]
    fn references_of_a_tree_with_a_table_are_followed() {
        let tree = tree_of(&fixture("root_tree_references"));
        assert!(tree.has_reference_table());
        assert_eq!(follow_references(&tree, REF_ENTRIES), Outcome::Ok);
        let friends = tree_of(&fixture("root_friend_references"));
        assert_eq!(follow_references(&friends, REF_ENTRIES), Outcome::Ok);
        assert!(reads_only("references") && !reads_only("key"));
    }

    /// A friend whose file is not with the tree's is a note, not a
    /// failure, said once for all the entries.
    #[test]
    fn a_friend_not_searched_is_noted() {
        let dir = TempDir::new("friend");
        let alone = dir.0.join("root_friend_references.root");
        std::fs::copy(fixture("root_friend_references"), &alone).expect("copy");
        let missing = dir.0.join("root_friend_references_friend.root");
        let os = std::fs::File::open(&missing).expect_err("not there");
        let got = follow_references(&tree_of(&alone), REF_ENTRIES);
        assert_eq!(
            got,
            Outcome::Noted(format!(
                "friend not searched: NotFound: cannot open `{}`: {os}; the tree's friend `h` \
                 (tree `hits` in `root_friend_references_friend.root`) is not searched for the \
                 objects references name: put its file where the tree names it, or allow its \
                 place with `ReadOptions::other_files`; or read the branches that hold the \
                 objects, and look them up with `References::from_values` (in key `t`)",
                missing.display()
            ))
        );
        assert!(fine("noted"));
    }

    /// A damaged table is refused, saying the first entry that fails and
    /// how many do; only the first entries asked for are read.
    #[test]
    fn a_damaged_table_is_refused() {
        // Entry 0 of the table, uncompressed in the fixture: its sixth
        // integer, a branch number, made one no branch has (as
        // tests/classes.rs does).
        let mut bytes = std::fs::read(fixture("root_tree_references")).expect("read");
        let entry: Vec<u8> = [-1_i32, 4, 0, 1, 2, 6]
            .iter()
            .flat_map(|i| i.to_be_bytes())
            .collect();
        let at = bytes
            .windows(entry.len())
            .position(|w| w == entry.as_slice())
            .expect("entry 0 of the table");
        bytes[at + 20..at + 24].copy_from_slice(&127_i32.to_be_bytes());
        let tree = File::from_source(bytes, ReadOptions::new())
            .expect("open")
            .tree("t")
            .expect("t");
        let damaged = |entries: u64| {
            Outcome::Refused(format!(
                "Malformed: entry 0 of the table of references is damaged: it puts unique ID 3 \
                 in branch number 127 (counted from 1), and its list holds 13 branches: the \
                 file is damaged; the tree's other branches read: read the branch that holds \
                 the objects, and look them up with `References::from_values` (in column \
                 `TRefTable`, in key `t`) (entry 0; 1 of the first {entries} entries fail)"
            ))
        };
        assert_eq!(follow_references(&tree, REF_ENTRIES), damaged(3));
        assert_eq!(follow_references(&tree, 2), damaged(2));
        assert_eq!(follow_references(&tree, 0), Outcome::Ok);
    }
}
