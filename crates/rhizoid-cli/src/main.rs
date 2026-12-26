//! The `rhizoid` command: inspect and check CERN ROOT files.

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context as _, Result};
use clap::{Parser, Subcommand};
use rhizoid_io::columnar::Scalars;
use rhizoid_io::tree::Branch;
use rhizoid_io::{DynObject, File, FileWriter, ReadOptions, Value, WriteOptions};

/// Inspect and check CERN ROOT files: local, or over HTTP(S), XRootD or dcap.
#[derive(Debug, Parser)]
#[command(name = "rhizoid", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
    /// Where else the files a tree names may be read from: those its
    /// branches keep baskets in, and those its friends are in. A directory,
    /// or a URL prefix (`root://host//data`, `https://host/data`); give it
    /// again for each. Without it, only files named next to the tree's are
    /// read.
    #[arg(long, global = true, value_name = "DIR_OR_URL")]
    other_files: Vec<String>,

    /// The largest object that is read, in bytes, decompressed; without it,
    /// 1 GiB.
    #[arg(long, global = true, value_name = "BYTES")]
    max_object_bytes: Option<u64>,
}

impl Cli {
    /// How files are read: from the places `--other-files` gives, with the
    /// grid's credentials when one of them is an XRootD or `gsidcap://` URL.
    fn read_options(&self) -> Result<ReadOptions> {
        let mut places = rhizoid_io::OtherFiles::new();
        let mut xrootd = false;
        let mut gsidcap = false;
        for place in &self.other_files {
            if let Some(path) = place.strip_prefix("file:") {
                anyhow::bail!(
                    "`--other-files {place}`: give a directory as a path (`{}`), not as a URL",
                    path.trim_start_matches("//")
                );
            }
            places = if is_url(place) {
                xrootd |= is_xrootd(place);
                gsidcap |= is_gsidcap(place);
                places.url_prefix(place)
            } else {
                places.directory(place)
            };
        }
        // An application reading any file: objects nested deep (a
        // geometry's volumes and nodes) are read on threads of rhizoid's
        // own, not refused.
        let mut read = ReadOptions::new().other_files(places).deep_threads(true);
        if let Some(most) = self.max_object_bytes {
            read = read.limits(rhizoid_io::ReadLimits::new().max_object_bytes(most));
        }
        if xrootd {
            read = read.xrootd(xrootd_options()?);
        }
        if gsidcap {
            read = read.dcap(dcap_options()?);
        }
        Ok(read)
    }
}

#[derive(Debug, Subcommand)]
enum Command {
    /// List the keys of a directory (`FILE` or `FILE:dir/sub`).
    Ls {
        /// File, optionally followed by `:` and a directory path.
        target: String,
        /// Long format: offset, sizes, compression ratio and date.
        #[arg(short, long)]
        long: bool,
        /// Recurse into subdirectories.
        #[arg(short, long)]
        recursive: bool,
    },
    /// Walk every record and decompress it; report anything wrong, and fail
    /// if the file is damaged or was not saved whole.
    Check {
        /// The file to check.
        file: PathBuf,
    },
    /// Print the file header.
    Header {
        /// The file to inspect.
        file: PathBuf,
    },
    /// Print an object, member by member (`FILE:path/to/object`).
    Dump {
        /// File, `:`, and the object's path (optionally with `;cycle`).
        target: String,
        /// Print arrays in full instead of their first values.
        #[arg(short, long)]
        full: bool,
    },
    /// Describe a tree: branches, types, baskets, clusters (`FILE:tree`).
    Tree {
        /// File, `:`, and the tree's path.
        target: String,
    },
    /// Describe an `RNTuple`: fields, types, clusters (`FILE:ntuple`).
    Rntuple {
        /// File, `:`, and the `RNTuple`'s path.
        target: String,
    },
    /// Print entries of a tree or an `RNTuple` (`FILE:name`).
    Scan {
        /// File, `:`, and the tree's path.
        target: String,
        /// Branches to print (default: every readable top-level branch).
        #[arg(short, long, value_delimiter = ',')]
        branches: Vec<String>,
        /// First entry.
        #[arg(short, long, default_value_t = 0)]
        start: u64,
        /// Number of entries.
        #[arg(short = 'n', long, default_value_t = 10)]
        count: u64,
    },
    /// List the class descriptions stored in a file.
    Streamers {
        /// The file to inspect.
        file: PathBuf,
        /// Only this class.
        #[arg(short, long)]
        class: Option<String>,
    },
    /// Write an empty, valid ROOT file.
    New {
        /// Where to write it.
        file: PathBuf,
        /// Byte-identical output (ROOT's `kReproducible`).
        #[arg(long)]
        reproducible: bool,
    },
    /// Copy a file without the free space its updates left.
    Compact {
        /// The file to copy; it is not changed.
        from: PathBuf,
        /// Where to write the copy.
        to: PathBuf,
    },
    /// Merge files: their trees and `RNTuple`s become one of each, their data
    /// copied without being decompressed.
    Merge {
        /// The file to write.
        to: PathBuf,
        /// The files to merge; they are not changed.
        #[arg(required = true)]
        from: Vec<PathBuf>,
        /// What to do about an object, such as a histogram, that several
        /// files have under one name (they are not added).
        #[arg(long, value_enum, default_value_t = Repeated::Refuse)]
        repeated: Repeated,
    },
}

/// What to do about an object that several files have under one name.
#[derive(Clone, Copy, Debug, clap::ValueEnum)]
enum Repeated {
    /// Stop.
    Refuse,
    /// Keep the first.
    First,
    /// Keep all, as cycles of the name.
    Cycles,
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(code) => code,
        Err(e) => {
            let mut err = std::io::stderr().lock();
            let text = chain(&e);
            let _ = writeln!(err, "rhizoid: {text}");
            // rhizoid-io names its option; here it is a flag.
            if text.contains("`ReadOptions::other_files`") {
                let _ = writeln!(
                    err,
                    "rhizoid: from the command line, allow a directory or a URL prefix with \
                     `--other-files DIR_OR_URL`"
                );
            }
            if text.contains("`ReadLimits::max_object_bytes`") {
                let _ = writeln!(
                    err,
                    "rhizoid: from the command line, allow more with `--max-object-bytes BYTES`"
                );
            }
            // Nor is there a sink here.
            if text.contains("`FileWriter::create_in`") {
                let _ = writeln!(
                    err,
                    "rhizoid: from the command line, write a local file, then copy it there"
                );
            }
            ExitCode::FAILURE
        }
    }
}

/// An error and its causes, `: `-separated, leaving out a cause whose text
/// the message before it already holds (rhizoid-io's I/O errors carry their
/// cause's text and the cause itself).
fn chain(e: &anyhow::Error) -> String {
    let mut out = String::new();
    for cause in e.chain() {
        let text = cause.to_string();
        if out.contains(&text) {
            continue;
        }
        if !out.is_empty() {
            out.push_str(": ");
        }
        out.push_str(&text);
    }
    out
}

/// Whether `s` is a URL: a scheme of letters, digits and `+`, then `://`.
fn is_url(s: &str) -> bool {
    s.split_once("://").is_some_and(|(scheme, _)| {
        !scheme.is_empty()
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '+')
    })
}

/// Whether a URL is one of XRootD.
fn is_xrootd(s: &str) -> bool {
    s.split_once("://").is_some_and(|(scheme, _)| {
        matches!(
            scheme.to_ascii_lowercase().as_str(),
            "root" | "xroot" | "roots" | "xroots"
        )
    })
}

/// Whether a URL is one of dcap with GSI.
fn is_gsidcap(s: &str) -> bool {
    s.split_once("://")
        .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case("gsidcap"))
}

/// XRootD's options with the grid's credentials, found where XRootD's own
/// client finds them.
fn xrootd_options() -> Result<rhizoid_io::io::XrootdOptions> {
    rhizoid_io::io::XrootdOptions::from_env().context("the grid's credentials in the environment")
}

/// dcap's options with the grid's credentials, found where libdcap finds
/// them.
fn dcap_options() -> Result<rhizoid_io::io::DcapOptions> {
    rhizoid_io::io::DcapOptions::from_env().context("the grid's credentials in the environment")
}

/// Opens a local path or a URL: `http(s)://`, `dav(s)://`, `root(s)://`
/// (XRootD), `dcap://` and `gsidcap://` (dCache), `file://`; another scheme
/// is refused with what to use instead. The files a tree names are read as
/// `read` allows.
fn open_file(path: &std::path::Path, read: &ReadOptions) -> Result<File> {
    let s = path.to_string_lossy();
    if s.starts_with("file:") {
        return Ok(File::open_url(&s, read.clone())?);
    }
    if is_url(&s) {
        // The grid's credentials, for XRootD and gsidcap:// only.
        if is_xrootd(&s) {
            return Ok(File::open_url(&s, read.clone().xrootd(xrootd_options()?))?);
        }
        if is_gsidcap(&s) {
            return Ok(File::open_url(&s, read.clone().dcap(dcap_options()?))?);
        }
        return Ok(File::open_url(&s, read.clone())?);
    }
    Ok(File::open(path, read.clone())?)
}

/// The file a target names, and the path in it.
fn split_target(target: &str) -> (PathBuf, String) {
    let (file, path) = rhizoid_io::split_target(target);
    (PathBuf::from(file), path.to_owned())
}

#[expect(clippy::too_many_lines, reason = "one arm per command")]
fn run(cli: Cli) -> Result<ExitCode> {
    let mut out = std::io::stdout().lock();
    let read = &cli.read_options()?;
    match cli.command {
        Command::Ls {
            target,
            long,
            recursive,
        } => {
            let (path, dir) = split_target(&target);
            let file = open_file(&path, read)?;
            for d in file.diagnostics() {
                writeln!(std::io::stderr().lock(), "warning: {d}")?;
            }
            let root = file.root().subdir(&dir)?;
            list(&mut out, &root, long, recursive, &mut Vec::new())?;
        }
        Command::Check { file: path } => {
            let report = open_file(&path, read)?.check()?;
            writeln!(
                out,
                "{}: {} records ({} compressed), {} gaps ({} bytes), {} free segments",
                path.display(),
                report.records,
                report.compressed,
                report.gaps,
                report.gap_bytes,
                report.free_segments
            )?;
            if let Some(d) = &report.recovered {
                writeln!(out, "error: {d}")?;
            }
            for (at, e) in &report.errors {
                writeln!(out, "error at {at}: {e}")?;
            }
            if let Some(why) = &report.stopped {
                writeln!(out, "walk stopped: {why}")?;
            }
            if !report.is_ok() {
                return Ok(ExitCode::FAILURE);
            }
            writeln!(out, "OK")?;
        }
        Command::Header { file: path } => {
            let file = open_file(&path, read)?;
            let h = file.header();
            writeln!(out, "name         {}", file.name())?;
            writeln!(out, "title        {}", file.title())?;
            writeln!(out, "version      {}", h.version())?;
            writeln!(out, "large        {}", h.is_large())?;
            writeln!(out, "begin / end  {} / {}", h.begin(), h.end())?;
            writeln!(
                out,
                "StreamerInfo {} ({} bytes)",
                h.seek_info(),
                h.nbytes_info()
            )?;
            writeln!(out, "free list    {}", h.seek_free())?;
            writeln!(out, "compression  {}", h.compression_setting())?;
        }
        Command::Dump { target, full } => dump_object(&mut out, &target, full, read)?,
        Command::Tree { target } => show_tree(&mut out, &target, read)?,
        Command::Rntuple { target } => show_rntuple(&mut out, &target, read)?,
        Command::Scan {
            target,
            branches,
            start,
            count,
        } => scan(&mut out, &target, branches, (start, count), read)?,
        Command::Streamers { file: path, class } => {
            let file = open_file(&path, read)?;
            for info in file.streamer_infos()? {
                if class.as_deref().is_none_or(|c| c == info.class_name()) {
                    writeln!(out, "{info}")?;
                }
            }
        }
        Command::New {
            file: path,
            reproducible,
        } => {
            FileWriter::create(&path, WriteOptions::new().reproducible(reproducible))?.finish()?;
            writeln!(out, "wrote {}", path.display())?;
        }
        Command::Compact { from, to } => {
            let after = rhizoid_io::compact(
                &from,
                &to,
                rhizoid_io::CompactOptions::new().read(read.clone()),
            )?;
            let before = std::fs::metadata(&from)
                .with_context(|| format!("cannot open {}", from.display()))?
                .len();
            writeln!(out, "wrote {}: {after} bytes, from {before}", to.display())?;
        }
        Command::Merge { to, from, repeated } => {
            let repeated = match repeated {
                Repeated::Refuse => rhizoid_io::Repeated::Refuse,
                Repeated::First => rhizoid_io::Repeated::First,
                Repeated::Cycles => rhizoid_io::Repeated::Cycles,
            };
            let options = rhizoid_io::MergeOptions::new()
                .repeated(repeated)
                .read(read.clone());
            let len = rhizoid_io::merge(&from, &to, options)
                .with_context(|| format!("cannot merge into {}", to.display()))?;
            let files = from.len();
            writeln!(
                out,
                "wrote {}: {len} bytes, from {files} files",
                to.display()
            )?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// How deep directories and fields are shown.
const MAX_DEPTH: usize = 256;

fn list(
    out: &mut impl Write,
    dir: &rhizoid_io::Directory,
    long: bool,
    recursive: bool,
    above: &mut Vec<u64>,
) -> Result<()> {
    let indent = "  ".repeat(above.len());
    for k in dir.keys() {
        if long {
            let ratio = if k.stored_len() > 0 {
                f64::from(k.object_len()) / f64::from(k.stored_len())
            } else {
                0.0
            };
            writeln!(
                out,
                "{indent}{:<24} {:<16} {:>12} {:>10} {:>10} {:>5.2}x  {}  {}",
                format!("{};{}", k.name(), k.cycle()),
                k.class_name(),
                k.offset().to_string(),
                k.stored_len(),
                k.object_len(),
                ratio,
                k.datime(),
                k.title()
            )?;
        } else {
            writeln!(out, "{indent}{k}")?;
        }
        if recursive && k.is_directory() {
            let name = format!("{};{}", k.name(), k.cycle());
            // A damaged file may list a directory inside itself.
            let at = k.offset().get();
            anyhow::ensure!(!above.contains(&at), "directory {name} contains itself");
            anyhow::ensure!(above.len() < MAX_DEPTH, "directories too deep");
            above.push(at);
            let sub = dir.subdir(&name)?;
            list(out, &sub, long, recursive, above)?;
            above.pop();
        }
    }
    Ok(())
}

fn dump_object(out: &mut impl Write, target: &str, full: bool, read: &ReadOptions) -> Result<()> {
    let (path, object) = split_target(target);
    anyhow::ensure!(!object.is_empty(), "give the object as FILE:path");
    let file = open_file(&path, read)?;
    match file.get::<Value>(&object)? {
        Value::Object(obj) => dump(out, &obj, full, 0)?,
        // An object rhizoid cannot decode, a collection, a string.
        other => writeln!(out, "{other}")?,
    }
    for d in file.diagnostics() {
        writeln!(std::io::stderr().lock(), "warning: {d}")?;
    }
    Ok(())
}

fn open_tree(target: &str, read: &ReadOptions) -> Result<rhizoid_io::Tree> {
    let (path, name) = split_target(target);
    anyhow::ensure!(!name.is_empty(), "give the tree as FILE:path");
    let file = open_file(&path, read)?;
    Ok(file.tree(&name)?)
}

fn show_tree(out: &mut impl Write, target: &str, read: &ReadOptions) -> Result<()> {
    let tree = open_tree(target, read)?;
    writeln!(
        out,
        "{} \"{}\": {} entries, {} clusters",
        tree.name(),
        tree.title(),
        tree.len(),
        tree.clusters().len()
    )?;
    let header = [
        "branch", "read as", "entries", "baskets", "bytes", "on disk", "title",
    ];
    let mut rows = vec![header.map(str::to_owned)];
    for b in tree.branches() {
        describe(&mut rows, b, 0);
    }
    write_rows(out, &rows)
}

fn describe_field(rows: &mut Vec<[String; 3]>, f: &rhizoid_io::ntuple::Field<'_>, depth: usize) {
    rows.push([f.path(), f.type_name().to_owned(), f.reads_as()]);
    if depth >= MAX_DEPTH {
        return; // the rest cannot be read
    }
    for sub in f.fields() {
        describe_field(rows, &sub, depth + 1);
    }
}

fn show_rntuple(out: &mut impl Write, target: &str, read: &ReadOptions) -> Result<()> {
    let (path, name) = split_target(target);
    anyhow::ensure!(!name.is_empty(), "give the RNTuple as FILE:path");
    let nt = open_file(&path, read)?.rntuple(&name)?;
    let version = nt.format_version().map(|v| v.to_string()).join(".");
    writeln!(
        out,
        "{} \"{}\": {} entries, {} clusters, format {version}, written by {}",
        nt.name(),
        nt.description(),
        nt.len(),
        nt.clusters().len(),
        nt.written_by()
    )?;
    let mut rows = vec![["field", "type", "read as"].map(str::to_owned)];
    for f in nt.fields() {
        describe_field(&mut rows, &f, 0);
    }
    write_rows(out, &rows)
}

/// Reads one column of a tree or an `RNTuple` over a range of entries, a
/// value an entry.
type Reader = Box<dyn Fn(&str, std::ops::Range<u64>) -> rhizoid_io::Result<Vec<Value>>>;

fn scan(
    out: &mut impl Write,
    target: &str,
    branches: Vec<String>,
    (start, count): (u64, u64),
    read: &ReadOptions,
) -> Result<()> {
    let (path, name) = split_target(target);
    anyhow::ensure!(!name.is_empty(), "give the tree or RNTuple as FILE:path");
    let file = open_file(&path, read)?;
    let is_ntuple = file.keys().any(|k| {
        k.name() == name.split(';').next().unwrap_or_default() && k.class_name() == "ROOT::RNTuple"
    });
    // By default the top-level ones: a split object whole, a collection's
    // items, as values.
    let (total, names, read): (u64, Vec<String>, Reader) = if is_ntuple {
        let nt = file.rntuple(&name)?;
        let names = if branches.is_empty() {
            nt.fields()
                .iter()
                .filter(|f| f.field_type().is_ok())
                .map(|f| f.name().to_owned())
                .collect()
        } else {
            branches
        };
        let len = nt.len();
        let read = move |n: &str, r| nt.column::<Value>(n)?.read(r);
        (len, names, Box::new(read))
    } else {
        let tree = file.tree(&name)?;
        let names = if branches.is_empty() {
            // As the tree's columns: not those that hold none of its
            // entries (switched off when it was copied).
            tree.branches()
                .iter()
                .filter(|b| b.field_type().is_ok())
                .filter(|b| !tree.holds_none_of(b))
                .map(|b| b.unique_name().to_owned())
                .collect()
        } else {
            branches
        };
        let len = tree.len();
        let read = move |n: &str, r| tree.column::<Value>(n)?.read(r);
        (len, names, Box::new(read))
    };
    let end = start.saturating_add(count).min(total);
    let start = start.min(end);
    let columns: Vec<Vec<Value>> = names
        .iter()
        .map(|n| read(n, start..end))
        .collect::<rhizoid_io::Result<_>>()?;
    writeln!(out, "{:>8}  {}", "entry", names.join("  "))?;
    for (row, entry) in (start..end).enumerate() {
        let cells: Vec<String> = columns
            .iter()
            .map(|c| c.get(row).map(show).unwrap_or_default())
            .collect();
        writeln!(out, "{entry:>8}  {}", cells.join("  "))?;
    }
    Ok(())
}

/// Rows of a listing, each column as wide as its widest cell; numbers to
/// the right, the last column as it is.
fn write_rows<const N: usize>(out: &mut impl Write, rows: &[[String; N]]) -> Result<()> {
    let mut widths = [0; N];
    for row in rows {
        for (w, cell) in widths.iter_mut().zip(row) {
            *w = (*w).max(cell.chars().count());
        }
    }
    for row in rows {
        let cells: Vec<String> = row
            .iter()
            .zip(widths)
            .enumerate()
            .map(|(i, (cell, w))| match (i + 1 == N, i > 1) {
                (true, _) => cell.clone(),
                (false, true) => format!("{cell:>w$}"),
                (false, false) => format!("{cell:<w$}"),
            })
            .collect();
        writeln!(out, "{}", cells.join("  ").trim_end())?;
    }
    Ok(())
}

fn describe(rows: &mut Vec<[String; 7]>, b: &Branch, depth: usize) {
    rows.push([
        format!("{}{}", "  ".repeat(depth), b.unique_name()),
        b.reads_as(),
        b.len().to_string(),
        b.num_baskets().to_string(),
        b.uncompressed_bytes().to_string(),
        b.compressed_bytes().to_string(),
        b.title().to_owned(),
    ]);
    for sub in b.branches() {
        describe(rows, sub, depth + 1);
    }
}

fn values(a: &Scalars, range: std::ops::Range<usize>) -> String {
    let mut items: Vec<String> = range
        .clone()
        .filter_map(|i| a.get(i))
        .map(|v| v.to_string())
        .collect();
    if a.len() > range.end {
        items.push(format!("… {} more", a.len() - range.end));
    }
    format!("[{}]", items.join(", "))
}

/// A value, compactly: objects as `{member: value, …}`, lists and arrays
/// up to 8 items.
fn show(v: &Value) -> String {
    match v {
        Value::Object(o) => {
            let mut parts = Vec::new();
            members(o, &mut parts);
            format!("{}{{{}}}", o.class(), parts.join(", "))
        }
        Value::List(items) => {
            let mut shown: Vec<String> = items.iter().take(8).map(show).collect();
            if items.len() > 8 {
                shown.push(format!("… {} more", items.len() - 8));
            }
            format!("[{}]", shown.join(", "))
        }
        Value::Array(a) => values(a, 0..a.len().min(8)),
        v => v.to_string(),
    }
}

/// The members of an object, those of its bases first (but `TObject`'s,
/// which say nothing of the data), as `name: value`.
fn members(o: &DynObject, parts: &mut Vec<String>) {
    for base in o.bases().iter().filter(|b| b.class() != "TObject") {
        members(base, parts);
    }
    parts.extend(o.members().map(|(n, m)| format!("{n}: {}", show(m))));
}

/// An object's id, which references to it name, if it has one.
fn id(o: &DynObject) -> String {
    o.id().map(|id| format!(" #{id}")).unwrap_or_default()
}

/// Prints an object as an indented tree: bases first, then members.
fn dump(out: &mut impl Write, obj: &DynObject, full: bool, depth: usize) -> Result<()> {
    let indent = "  ".repeat(depth);
    if depth == 0 {
        writeln!(
            out,
            "{}{} (version {})",
            obj.class(),
            id(obj),
            obj.version()
        )?;
    }
    for base in obj.bases() {
        writeln!(out, "{indent}  [{} v{}]", base.class(), base.version())?;
        dump(out, base, full, depth + 1)?;
    }
    for (name, value) in obj.members() {
        match value {
            Value::Object(o) => {
                writeln!(
                    out,
                    "{indent}  {name}: {}{} (version {})",
                    o.class(),
                    id(o),
                    o.version()
                )?;
                dump(out, o, full, depth + 1)?;
            }
            Value::List(items) => {
                writeln!(out, "{indent}  {name}: list of {}", items.len())?;
                for (i, item) in items.iter().enumerate() {
                    match item {
                        Value::Object(o) => {
                            writeln!(
                                out,
                                "{indent}    [{i}] {}{} (version {})",
                                o.class(),
                                id(o),
                                o.version()
                            )?;
                            dump(out, o, full, depth + 2)?;
                        }
                        v => writeln!(out, "{indent}    [{i}] {v}")?,
                    }
                }
            }
            Value::Array(a) if full => {
                let values: Vec<String> = (0..a.len())
                    .filter_map(|i| a.get_f64(i))
                    .map(|v| v.to_string())
                    .collect();
                writeln!(
                    out,
                    "{indent}  {name}: [{}; {}] [{}]",
                    a.type_name(),
                    a.len(),
                    values.join(", ")
                )?;
            }
            v => writeln!(out, "{indent}  {name}: {v}")?,
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_shown_in_part_say_how_many_more() {
        let list = Value::List((0..10).map(Value::I32).collect());
        assert_eq!(show(&list), "[0, 1, 2, 3, 4, 5, 6, 7, … 2 more]");
        let array = Value::Array(Scalars::I32((0..10).collect()));
        assert_eq!(show(&array), "[0, 1, 2, 3, 4, 5, 6, 7, … 2 more]");
        let short = Value::Array(Scalars::I32(vec![1, 2]));
        assert_eq!(show(&short), "[1, 2]");
    }

    #[test]
    fn targets_split_on_colon_but_not_drive_letters() {
        assert_eq!(
            split_target("f.root"),
            (PathBuf::from("f.root"), String::new())
        );
        assert_eq!(
            split_target("f.root:a/b"),
            (PathBuf::from("f.root"), "a/b".into())
        );
        assert_eq!(
            split_target("https://h.org:8080/d/f.root:dir/t"),
            (PathBuf::from("https://h.org:8080/d/f.root"), "dir/t".into())
        );
        assert_eq!(
            split_target("root://eospublic.cern.ch:1094//eos/f.root:Events"),
            (
                PathBuf::from("root://eospublic.cern.ch:1094//eos/f.root"),
                "Events".into()
            )
        );
        assert_eq!(
            split_target("https://h.org/f.root"),
            (PathBuf::from("https://h.org/f.root"), String::new())
        );
        assert_eq!(
            split_target(r"C:\x\f.root:dir"),
            (PathBuf::from(r"C:\x\f.root"), "dir".into())
        );
    }

    fn fixture(name: &str) -> File {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../rhizoid-io/tests/data")
            .join(name);
        File::open(path, ReadOptions::new()).expect("fixture")
    }

    /// Columns are as wide as their widest cell: the first two to the left,
    /// the others to the right, and the last as it is.
    #[test]
    fn rows_are_aligned_by_column() {
        let rows = [
            ["a", "bb", "ccc", "last"].map(str::to_owned),
            ["aaaa", "b", "c", "x"].map(str::to_owned),
        ];
        let mut out = Vec::new();
        write_rows(&mut out, &rows).expect("write");
        assert_eq!(
            String::from_utf8(out).expect("text"),
            "a     bb  ccc  last\naaaa  b     c  x\n"
        );
    }

    /// A sub-branch is indented under its branch.
    #[test]
    fn sub_branches_are_indented() {
        let tree = fixture("root_user_tree.root").tree("t").expect("tree");
        let b = tree
            .branches()
            .iter()
            .find(|b| !b.branches().is_empty())
            .expect("a split branch");
        let mut rows = Vec::new();
        describe(&mut rows, b, 0);
        assert!(!rows[0][0].starts_with(' '));
        assert!(
            rows[1][0].starts_with("  ") && !rows[1][0].starts_with("   "),
            "{}",
            rows[1][0]
        );
    }

    /// Fields deeper than `MAX_DEPTH` are not listed.
    #[test]
    fn fields_are_listed_to_a_depth() {
        let nt = fixture("root_ntuple_types.root")
            .rntuple("nt")
            .expect("rntuple");
        let f = nt
            .fields()
            .into_iter()
            .find(|f| f.fields().into_iter().any(|sub| !sub.fields().is_empty()))
            .expect("a field of fields of fields");
        let mut rows = Vec::new();
        describe_field(&mut rows, &f, MAX_DEPTH - 1);
        assert_eq!(rows.len(), 1 + f.fields().len());
    }

    /// A list of exactly 8 items is shown whole, with nothing more.
    #[test]
    fn eight_values_are_shown_whole() {
        let list = Value::List((0..8).map(Value::I32).collect());
        assert_eq!(show(&list), "[0, 1, 2, 3, 4, 5, 6, 7]");
    }

    /// An object built with a base of a base, an object member, a list of
    /// an object and a number, and an array.
    fn nested() -> DynObject {
        let item = DynObject::new("Item")
            .with_base(DynObject::new("ItemBase").with("ib", 6_i32))
            .with("i", 4_i32);
        DynObject::new("Top")
            .with_base(
                DynObject::new("Base")
                    .with_base(DynObject::new("Root").with("r", 3_i32))
                    .with("b", 2_i32),
            )
            .with(
                "o",
                DynObject::new("Mid").with("m", DynObject::new("Inner").with("x", 1_i32)),
            )
            .with("l", vec![Value::from(item), Value::I32(5)])
            .with("a", Scalars::I32((1..=10).collect()))
    }

    /// Bases, members and the objects of lists are indented by depth, the
    /// class line printed once; an array is whole only with `full`.
    #[test]
    fn dump_indents_by_depth() {
        let tree = "Top (version 0)\n\
                    \x20 [Base v0]\n\
                    \x20   [Root v0]\n\
                    \x20     r: 3\n\
                    \x20   b: 2\n\
                    \x20 o: Mid (version 0)\n\
                    \x20   m: Inner (version 0)\n\
                    \x20     x: 1\n\
                    \x20 l: list of 2\n\
                    \x20   [0] Item (version 0)\n\
                    \x20     [ItemBase v0]\n\
                    \x20       ib: 6\n\
                    \x20     i: 4\n\
                    \x20   [1] 5\n";
        let obj = nested();
        let mut out = Vec::new();
        dump(&mut out, &obj, true, 0).expect("dump");
        assert_eq!(
            String::from_utf8(out).expect("text"),
            format!("{tree}  a: [i32; 10] [1, 2, 3, 4, 5, 6, 7, 8, 9, 10]\n")
        );
        let mut out = Vec::new();
        dump(&mut out, &obj, false, 0).expect("dump");
        assert_eq!(
            String::from_utf8(out).expect("text"),
            format!("{tree}  a: [i32; 10] [1, 2, 3, 4, 5, 6, 7, 8, …]\n")
        );
    }

    /// The long listing gives each key's compression ratio: its object's
    /// length over its stored length.
    #[test]
    fn long_listing_gives_the_ratio() {
        let file = fixture("root_hists.root");
        let root = file.root();
        let mut out = Vec::new();
        list(&mut out, &root, true, false, &mut Vec::new()).expect("list");
        let text = String::from_utf8(out).expect("text");
        let lines: Vec<&str> = text.lines().collect();
        let keys: Vec<_> = root.keys().collect();
        assert_eq!(lines.len(), keys.len(), "{text}");
        assert!(!keys.is_empty());
        let mut compressed = false;
        for (line, k) in lines.iter().zip(&keys) {
            assert!(k.stored_len() > 0);
            compressed |= k.stored_len() != k.object_len();
            let ratio = f64::from(k.object_len()) / f64::from(k.stored_len());
            let shown = format!(" {ratio:>5.2}x  ");
            assert!(line.contains(&shown), "{shown:?} in {line}");
        }
        assert!(compressed, "a compressed key: {text}");
    }
}
