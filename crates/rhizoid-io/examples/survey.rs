//! Reads every branch of real experiment files (and every field of their
//! `RNTuple`s, counted as branches) and says what it could not:
//! the branches it refused, and those it read with objects kept undecoded
//! or misread (an object that did not end where its byte count says),
//! by reason. With a list of files and how many of each they may have, it
//! fails when a file has more (the nightly `survey` job).
//!
//! ```text
//! cargo run --release -p rhizoid-io --features http,xrootd --example survey -- URL…
//! cargo run --release -p rhizoid-io --features http,xrootd --example survey -- --list tools/real-files.txt
//! cargo run --release -p rhizoid-io --features http,xrootd --example survey -- --list tools/real-files.txt --shard 1/10
//! ```
//!
//! A list has a file a line: the most branches it may refuse, the most it
//! may keep undecoded, the seconds the survey and the comparison with
//! uproot took it on the nightly, and its URL; `#` starts a comment.
//! `--shard I/N` reads the I-th of N shares of it, balanced by the
//! survey's seconds, a long file in parts (tests/support/shares.rs). A
//! file read in parts must allow 0 refused and 0 undecoded, as each part
//! is held to that: the other parts are not seen. `ENTRIES` (5 by
//! default) is how many entries of each branch are read; `WORKERS` (8) how
//! many branches of a tree or fields of an `RNTuple` are read at once: the
//! round trips to the server take the time. A field and each of its
//! sub-fields count apart, as a branch and its sub-branches do.
//!
//! A read that fails on the network is tried again; one that still does is
//! counted apart, and a file that cannot be reached is a warning: a server
//! that is down is no regression. After 20 branches failed so one after
//! the other (in the order their reads ended), the rest of the file is not
//! read, with a warning.

#![expect(clippy::print_stdout, reason = "an example")]

use std::collections::{BTreeMap, HashSet};
use std::process::ExitCode;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use rhizoid_io::columnar::Column;
use rhizoid_io::io::{Coalesce, CoalesceOptions, ReadCache, XrootdOptions, XrootdSource};
use rhizoid_io::ntuple::Field;
use rhizoid_io::tree::{Branch, Tree};
use rhizoid_io::{DynObject, ErrorKind, File, RNTuple, ReadOptions, Value};

#[path = "../tests/support/shares.rs"]
mod shares;
use shares::Part;

/// How many times a read that failed on the network is tried again.
const RETRIES: u32 = 2;

/// After this many branches in a row failed on the network, the rest of a
/// file is not read: the server is down, and the job must not run past its
/// time to say so.
const GIVE_UP_AFTER: usize = 20;

/// What one file came to.
#[derive(Default)]
struct Survey {
    branches: usize,
    refused: usize,
    undecoded: usize,
    /// Branches that failed on the network, however many times tried.
    network: usize,
    /// Trees and `RNTuple`s with no entries: nothing of them is read.
    empty_trees: usize,
    /// `RNTuple`s, whose fields count as branches.
    rntuples: usize,
    /// Branches that failed on the network one after the other, up to now.
    failing_in_a_row: usize,
    /// Branches not read: the network had failed too often in a row.
    skipped: usize,
    /// Reason, with its count and a few branches that have it.
    reasons: BTreeMap<String, (usize, Vec<String>)>,
}

impl Survey {
    fn note(&mut self, reason: String, branch: &str) {
        let (count, examples) = self.reasons.entry(reason).or_default();
        *count += 1;
        if examples.len() < 3 {
            examples.push(branch.to_owned());
        }
    }
}

/// A reason, without what varies from branch to branch: names in
/// backquotes, and numbers.
fn reason(e: &rhizoid_io::Error) -> String {
    let text = e.to_string();
    let first = text.lines().next().unwrap_or_default();
    let mut out = String::new();
    for (i, part) in first.split('`').enumerate() {
        out.push_str(if i % 2 == 0 { part } else { "…" });
    }
    out.split(' ')
        .map(|w| {
            if w.len() < 12 && w.chars().any(|c| c.is_ascii_digit()) {
                "N"
            } else {
                w
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Whether an error is the network's, not the file's.
fn network(e: &rhizoid_io::Error) -> bool {
    matches!(e.kind(), ErrorKind::Io)
}

/// `read`, tried again while it fails on the network.
fn retried<T>(mut read: impl FnMut() -> rhizoid_io::Result<T>) -> rhizoid_io::Result<T> {
    let mut tries = 0;
    loop {
        match read() {
            Err(e) if network(&e) && tries < RETRIES => {
                tries += 1;
                std::thread::sleep(Duration::from_secs(2));
            }
            done => return done,
        }
    }
}

/// The classes of the objects kept undecoded in a value.
fn undecoded(v: &Value, out: &mut Vec<String>) {
    match v {
        // A reference to an object of the same key is a `Value::Ref`.
        Value::Opaque { class, .. } => {
            out.push(class.clone());
        }
        Value::List(items) => items.iter().for_each(|x| undecoded(x, out)),
        Value::Object(o) => undecoded_in(o, out),
        _ => {}
    }
}

fn undecoded_in(o: &DynObject, out: &mut Vec<String>) {
    for base in o.bases() {
        undecoded_in(base, out);
    }
    o.members().for_each(|(_, m)| undecoded(m, out));
}

fn all_branches<'t>(b: &'t Branch, out: &mut Vec<&'t Branch>) {
    out.push(b);
    for c in b.branches() {
        all_branches(c, out);
    }
}

fn all_fields<'n>(f: Field<'n>, out: &mut Vec<Field<'n>>) {
    let children = f.fields();
    out.push(f);
    for c in children {
        all_fields(c, out);
    }
}

/// The classes of the objects kept undecoded in a column, to any depth.
fn undecoded_column(c: &Column, out: &mut Vec<String>) {
    match c {
        Column::Objects(values) => values.iter().for_each(|v| undecoded(v, out)),
        Column::List { items, .. } | Column::Array { items, .. } => undecoded_column(items, out),
        Column::Struct { fields, .. } => fields.iter().for_each(|(_, f)| undecoded_column(f, out)),
        Column::Union { alternatives, .. } => {
            for a in alternatives {
                undecoded_column(a, out);
            }
        }
        _ => {}
    }
}

/// What reading one branch or field came to.
enum FieldRead {
    /// Read, with the classes kept undecoded.
    Read(Vec<String>),
    Network(String),
    Refused(String),
    /// Not tried: the network had failed too many times in a row.
    Skipped,
}

/// One field of an `RNTuple`, as its own type and as values: refused if
/// neither reads.
fn read_field(nt: &RNTuple, path: &str, end: u64) -> FieldRead {
    let read = retried(|| nt.read(path, 0..end));
    let values = retried(|| nt.column::<Value>(path).and_then(|c| c.read(0..end)));
    let mut kept = Vec::new();
    if let Ok(column) = &read {
        undecoded_column(column, &mut kept);
    }
    if let Ok(values) = &values {
        for v in values {
            undecoded(v, &mut kept);
        }
    }
    kept.sort();
    kept.dedup();
    match (read, values) {
        (Ok(_), _) | (_, Ok(_)) => FieldRead::Read(kept),
        (Err(e), Err(_)) if network(&e) => FieldRead::Network(format!("network: {}", reason(&e))),
        (Err(e), Err(_)) => FieldRead::Refused(format!("field: {}", reason(&e))),
    }
}

/// One branch of a tree, as it reads and as values: refused if neither
/// reads.
fn read_branch(tree: &Tree, name: &str, end: u64) -> FieldRead {
    let read = retried(|| tree.read(name, 0..end).map(drop));
    let values = retried(|| tree.column::<Value>(name).and_then(|c| c.read(0..end)));
    let mut kept = Vec::new();
    if let Ok(values) = &values {
        for v in values {
            undecoded(v, &mut kept);
        }
    }
    kept.sort();
    kept.dedup();
    match (read, values) {
        (Ok(()), _) | (_, Ok(_)) => FieldRead::Read(kept),
        (Err(e), Err(_)) if network(&e) => FieldRead::Network(format!("network: {}", reason(&e))),
        (Err(e), Err(_)) => FieldRead::Refused(reason(&e)),
    }
}

/// How many branches or fields are read at once: the round trips to a
/// remote file, not the CPU, take the time.
fn workers() -> usize {
    std::env::var("WORKERS")
        .ok()
        .and_then(|n| n.parse().ok())
        .filter(|&n| n > 0)
        .unwrap_or(8)
}

/// The branches of a tree or the fields of an `RNTuple`, by their paths,
/// each read with `read` and counted. They are read a few at a time; when
/// an object then turns out misread, they are read again one at a time, to
/// say which. Once `GIVE_UP_AFTER` in a row failed on the network, the rest
/// are not read.
fn survey_paths(
    file: &File,
    paths: &[String],
    survey: &mut Survey,
    read: impl Fn(&str) -> FieldRead + Sync,
) {
    let before = file.diagnostics().len();
    let next = AtomicUsize::new(0);
    let failing = AtomicUsize::new(survey.failing_in_a_row);
    let mut reads: Vec<(usize, FieldRead)> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..workers().min(paths.len()))
            .map(|_| {
                scope.spawn(|| {
                    let mut done = Vec::new();
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some(path) = paths.get(i) else { break };
                        if failing.load(Ordering::Relaxed) >= GIVE_UP_AFTER {
                            done.push((i, FieldRead::Skipped));
                            continue;
                        }
                        let read = read(path);
                        if matches!(read, FieldRead::Network(_)) {
                            failing.fetch_add(1, Ordering::Relaxed);
                        } else {
                            failing.store(0, Ordering::Relaxed);
                        }
                        done.push((i, read));
                    }
                    done
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|w| w.join().unwrap_or_default())
            .collect()
    });
    reads.sort_by_key(|(i, _)| *i);
    survey.failing_in_a_row = failing.into_inner();
    let mut misread = vec![false; paths.len()];
    if misread_since(file, before) {
        // Which: one at a time, of those that read (not again on a server
        // that is down).
        for (i, done) in &reads {
            if !matches!(done, FieldRead::Read(_)) {
                continue;
            }
            let path = &paths[*i];
            let at = file.diagnostics().len();
            let _ = read(path);
            misread[*i] = misread_since(file, at);
        }
    }
    for (i, read) in reads {
        let path = &paths[i];
        survey.branches += 1;
        if misread[i] {
            survey.note(
                "misread: an object did not end at its byte count".to_owned(),
                path,
            );
        }
        match read {
            FieldRead::Read(kept) => {
                if !kept.is_empty() || misread[i] {
                    survey.undecoded += 1;
                }
                for class in kept {
                    survey.note(format!("kept undecoded: {class}"), path);
                }
            }
            FieldRead::Network(why) => {
                survey.network += 1;
                survey.note(why, path);
            }
            FieldRead::Refused(why) => {
                survey.refused += 1;
                survey.note(why, path);
            }
            FieldRead::Skipped => survey.skipped += 1,
        }
    }
}

/// Every field of an `RNTuple`, to any depth (a field and each of its
/// sub-fields count apart), as a branch is: refused if it does not read.
fn survey_rntuple(
    file: &File,
    (nt, at): (&RNTuple, &str),
    entries: u64,
    part: Part,
    survey: &mut Survey,
) {
    survey.rntuples += 1;
    if nt.is_empty() {
        survey.empty_trees += 1;
        return;
    }
    let mut fields = Vec::new();
    for f in nt.fields() {
        all_fields(f, &mut fields);
    }
    let paths: Vec<String> = fields
        .iter()
        .map(Field::path)
        .filter(|f| part.holds(at, f))
        .collect();
    let end = entries.min(nt.len());
    survey_paths(file, &paths, survey, |path| read_field(nt, path, end));
}

/// Every branch of a tree, to any depth (a branch and each of its
/// sub-branches count apart): refused if it does not read.
fn survey_tree(
    file: &File,
    (tree, at): (&Tree, &str),
    entries: u64,
    part: Part,
    survey: &mut Survey,
) {
    if tree.is_empty() {
        survey.empty_trees += 1;
        return;
    }
    let mut branches = Vec::new();
    for b in tree.branches() {
        all_branches(b, &mut branches);
    }
    let end = entries.min(tree.len());
    // A branch is read by its name: one of a name already read is the same
    // branch to the tree.
    let mut names = HashSet::new();
    let mut paths = Vec::new();
    for b in branches {
        if !part.holds(at, b.unique_name()) {
            continue;
        }
        if names.insert(b.unique_name()) {
            paths.push(b.unique_name().to_owned());
        } else {
            survey.branches += 1;
            survey.note(
                "a name another branch has: not read".to_owned(),
                b.unique_name(),
            );
        }
    }
    survey_paths(file, &paths, survey, |name| read_branch(tree, name, end));
}

/// Whether an object did not end where its byte count says, since the
/// file had `before` diagnostics: read wrongly, though read.
fn misread_since(file: &File, before: usize) -> bool {
    file.diagnostics()
        .iter()
        .skip(before)
        .any(|d| d.message().contains("byte count"))
}

/// Opens a file, with patience for XRootD servers. Its objects may nest
/// deep (geometries): read as deep as they go, on threads of rhizoid's own.
fn open(url: &str) -> rhizoid_io::Result<File> {
    let read = ReadOptions::new().deep_threads(true);
    if url.starts_with("root://") {
        let options = XrootdOptions::new()
            .retries(6)
            .backoff(Duration::from_millis(500))
            .timeout(Duration::from_secs(30));
        let source = XrootdSource::new(url, options)?;
        File::from_source(
            ReadCache::new(Coalesce::new(source, CoalesceOptions::new())),
            read,
        )
    } else {
        File::open_url(url, read)
    }
}

fn survey(url: &str, entries: u64, part: Part) -> rhizoid_io::Result<Survey> {
    let file = retried(|| open(url))?;
    let mut survey = Survey::default();
    for dir in file.root().walk() {
        let dir = match dir {
            Ok(dir) => dir,
            Err(e) => {
                survey.refused += 1;
                survey.note(format!("directory: {}", reason(&e)), url);
                continue;
            }
        };
        // Every cycle is a key: the highest is the tree.
        let mut trees = HashSet::new();
        for key in dir.keys() {
            if survey.failing_in_a_row >= GIVE_UP_AFTER {
                break;
            }
            // An anchor of before ROOT 6.34 (format before 1.0): not read.
            if key.class_name() == "ROOT::Experimental::RNTuple"
                && trees.insert(key.name().to_owned())
            {
                let path = format!("{}/{}", dir.path().trim_end_matches('/'), key.name());
                survey.refused += 1;
                survey.note(
                    "rntuple: a ROOT::Experimental::RNTuple (before format 1.0), not read"
                        .to_owned(),
                    &path,
                );
            }
            if key.class_name() == "ROOT::RNTuple" && trees.insert(key.name().to_owned()) {
                let path = format!("{}/{}", dir.path().trim_end_matches('/'), key.name());
                match retried(|| dir.rntuple(key.name())) {
                    Ok(nt) => survey_rntuple(&file, (&nt, &path), entries, part, &mut survey),
                    Err(e) if network(&e) => {
                        survey.network += 1;
                        survey.failing_in_a_row += 1;
                        survey.note(format!("network: {}", reason(&e)), &path);
                    }
                    // One that does not open hides its fields: it counts.
                    Err(e) => {
                        survey.refused += 1;
                        survey.note(format!("rntuple: {}", reason(&e)), &path);
                    }
                }
            }
            if key.class_name() == "TTree" && trees.insert(key.name().to_owned()) {
                let path = format!("{}/{}", dir.path().trim_end_matches('/'), key.name());
                let before = file.diagnostics().len();
                let tree = retried(|| dir.tree(key.name()));
                // What its object holds (ALICE's `AliESDEvent` in its
                // `UserInfo`), misread: it counts, as a branch would.
                if misread_since(&file, before) {
                    survey.undecoded += 1;
                    survey.note(
                        "misread: an object of the tree did not end at its byte count".to_owned(),
                        &path,
                    );
                }
                match tree {
                    Ok(tree) => survey_tree(&file, (&tree, &path), entries, part, &mut survey),
                    Err(e) if network(&e) => {
                        survey.network += 1;
                        survey.failing_in_a_row += 1;
                        survey.note(format!("network: {}", reason(&e)), &path);
                    }
                    // A tree that does not open hides its branches: it counts.
                    Err(e) => {
                        survey.refused += 1;
                        survey.note(format!("tree: {}", reason(&e)), &path);
                    }
                }
            }
        }
    }
    // Past its last diagnostic kept, a file's misreads are not seen: as
    // one, so that the list cannot pass for a file it could not check.
    if file.diagnostics_full() {
        survey.undecoded += 1;
        survey.note(
            "diagnostics full: misreads from then on not seen".to_owned(),
            url,
        );
    }
    Ok(survey)
}

/// The files the arguments name, with what each may have, and the part of
/// it to read: URLs, which may have anything, or a list, or a share of a
/// list. A file read in parts must be allowed nothing: a part cannot be
/// held to its file's numbers, as the other parts are not seen.
fn files(args: &[String]) -> Result<Vec<(usize, usize, String, Part)>, String> {
    let (path, (i, n)) = match shares::survey_args(args)? {
        shares::Wanted::Urls(urls) => {
            return Ok(urls
                .into_iter()
                .map(|u| (usize::MAX, usize::MAX, u, Part::WHOLE))
                .collect());
        }
        shares::Wanted::List { path, share } => (path, share),
    };
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{path}: {e}"))?;
    let listed = shares::parse(&path, &text)?;
    let parts = shares::parts(&listed, |f| f.survey, n);
    for (f, of) in listed.iter().zip(parts) {
        if of > 1 && (f.refused > 0 || f.undecoded > 0) {
            return Err(format!(
                "{path}: {} is read in {of} parts in {n} shares, and allows {} refused and {} \
                 undecoded: a part cannot be held to its file's numbers: fix the file's \
                 branches until both are 0, or read the list in fewer shares",
                f.url, f.refused, f.undecoded
            ));
        }
    }
    if n > 1 {
        println!("share {i}/{n} of {path}");
    }
    Ok(shares::assign(&listed, |f| f.survey, (i, n))?
        .into_iter()
        .map(|(f, part)| (f.refused, f.undecoded, f.url, part))
        .collect())
}

/// A limit, or `-` for none.
fn limit(n: usize) -> String {
    if n == usize::MAX {
        "-".to_owned()
    } else {
        n.to_string()
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let entries = match std::env::var("ENTRIES") {
        Err(_) => 5,
        Ok(s) => match s.parse() {
            Ok(n) => n,
            Err(e) => {
                println!("ENTRIES={s}: {e}");
                return ExitCode::FAILURE;
            }
        },
    };
    let files = match files(&args) {
        Ok(files) => files,
        Err(e) => {
            println!("{e}");
            return ExitCode::FAILURE;
        }
    };
    println!("{entries} entries of each branch");
    let (mut worse, mut reached) = (false, 0);
    for (may_refuse, may_keep, url, part) in &files {
        if part.of > 1 {
            println!("\n### {url} (part {})", part.arg());
        } else {
            println!("\n### {url}");
        }
        let start = std::time::Instant::now();
        let s = match survey(url, entries, *part) {
            Ok(s) => s,
            // The server, not the file: a warning.
            Err(e) if network(&e) => {
                println!("::warning::cannot reach {url}: {e}");
                continue;
            }
            Err(e) => {
                println!("cannot open it: {e}");
                worse = true;
                continue;
            }
        };
        reached += 1;
        println!(
            "{} branches: {} refused (at most {}), {} with objects kept undecoded or misread (at most {}), \
             {} failed on the network, {} empty trees, {} RNTuples, in {} s",
            s.branches,
            s.refused,
            limit(*may_refuse),
            s.undecoded,
            limit(*may_keep),
            s.network,
            s.empty_trees,
            s.rntuples,
            start.elapsed().as_secs(),
        );
        if s.skipped > 0 {
            println!(
                "::warning::gave up on {url}: {GIVE_UP_AFTER} branches in a row failed on the \
                 network, {} not read",
                s.skipped
            );
        } else if s.network > 0 {
            println!(
                "::warning::{url}: {} branches failed on the network",
                s.network
            );
        }
        let mut reasons: Vec<_> = s.reasons.into_iter().collect();
        reasons.sort_by_key(|(_, (count, _))| std::cmp::Reverse(*count));
        for (reason, (count, examples)) in reasons {
            println!(
                "{count:>6}  {reason}\n          e.g. {}",
                examples.join("; ")
            );
        }
        if s.refused > *may_refuse || s.undecoded > *may_keep {
            println!("WORSE than the list allows");
            worse = true;
        } else if s.skipped == 0
            && part.of == 1
            && (s.refused < *may_refuse && *may_refuse != usize::MAX
                || s.undecoded < *may_keep && *may_keep != usize::MAX)
        {
            println!("better than the list allows: lower its numbers");
        }
    }
    if reached == 0 && !files.is_empty() {
        println!("no file could be reached");
        worse = true;
    }
    if worse {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}
