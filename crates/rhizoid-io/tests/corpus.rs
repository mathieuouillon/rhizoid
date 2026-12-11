//! Every branch of every tree in a corpus of
//! ROOT-written files, compared with what uproot reads.
//!
//! Runs when `RHIZOID_CORPUS` names a directory of `.root` files and
//! `RHIZOID_ORACLE_PYTHON` a Python with uproot. With the features `http`
//! and `xrootd`, `RHIZOID_CORPUS_LIST` names a list of remote files
//! instead, as `tools/real-files.txt` lists them (the URL last on each
//! line): real experiment files, read where they are by both, compared
//! over their first entries. Writes a coverage report
//! to `RHIZOID_CORPUS_REPORT` (default: `corpus-report.md` in the temp dir).
//! Fails on any branch we read that disagrees with uproot; branches we do
//! not support yet are counted, not failed.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;

#[path = "support/corpus.rs"]
mod corpus;
mod support;

use corpus::Part;
use std::path::PathBuf;
use support::leaves::{Leaf, column_leaves, object_leaves_with_tobject, tolerance};

use rhizoid_io::tree::Branch;
use rhizoid_io::{Directory, File, ReadOptions, Tree};

/// How many entries of each branch are compared: `RHIZOID_CORPUS_ENTRIES`,
/// or 200. Real files take fewer: they have thousands of branches, and
/// what uproot reads of all of them is held at once.
fn entry_stop() -> u64 {
    std::env::var("RHIZOID_CORPUS_ENTRIES")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(200)
}

/// Branches where uproot is known to read wrongly, and why. For these, our
/// values must equal the start of uproot's values in every entry.
const UPROOT_OVER_READS: &[(&str, &str, &str)] = &[
    (
        "uproot-Event.root",
        "fTracks.fVertex[3]",
        "uproot reads 3x the values of a Double32_t[3] member of a split \
         TClonesArray, running into the next entries and then uninitialised \
         memory (1e-310); only entry 0's start can be compared, and each of our \
         entries holds 3 values per track (fTracks)",
    ),
    (
        "AliESDs.root",
        "(every fixed array of a split TClonesArray, `fCausality[4]`, `fPID[10]`)",
        "uproot reads n times the values of a member `[n]` of a split \
         TClonesArray, as `fVertex[3]` above",
    ),
];

/// Why the branches of objects holding an `edm::RefCore` are not compared.
const REF_CORE: &str = "uproot reads the version of each `edm::RefCore` in a split collection as a \
                        member, and finds more of them (CMS MiniAOD, AOD)";

/// Why a member of a split collection is not compared at an entry of no
/// items, when uproot gives it values there.
const EMPTY_ENTRY: &str = "uproot gives values to a member of a split collection at an entry \
                           whose count, which it reads alike, is 0 (CMS AOD of 2010)";

/// Branches uproot misreads (or rhizoid cannot hold), which are not
/// compared: why, by what their reading says, or by file and branch.
fn uproot_misreads(file: &str, b: &Branch) -> Option<&'static str> {
    let reads_as = b.reads_as();
    // An `edm::Ref` or `edm::Ptr` holds an `edm::RefCore`, as the AOD's
    // `l1extra` particles and tracks do in their whole collections.
    let holds_ref_core = reads_as.contains("edm::RefCore")
        || reads_as.contains("edm::Ptr<")
        || (file == "1EC938EF-ABEC-E211-94E0-90E6BA442F24.root"
            && matches!(
                b.name(),
                "l1extraL1JetParticles_l1extraParticles_Tau_RECO.obj"
                    | "recoTracks_cosmicMuons1Leg__RECO.obj"
            ));
    if holds_ref_core {
        return Some(REF_CORE);
    }
    if reads_as.contains("ElementLink<") {
        return Some(
            "uproot reads the header of each `ElementLink` in a collection as its key \
             (ATLAS PHYSLITE)",
        );
    }
    if reads_as.contains("Value (GenRunInfoProduct)")
        || reads_as.contains("Value (GenEventInfoProduct)")
    {
        return Some(
            "uproot reads the members of class type of an unsplit CMS generator product \
             without their headers: a cross section of 3.7e-248 for 12.11 pb",
        );
    }
    if b.name().ends_with(".hash_") {
        return Some(
            "ours: an `edm::Hash` is binary, and a `Value::String` replaces the \
             bytes that are not UTF-8",
        );
    }
    if file == "AliESDs.root" && reads_as.contains("TString of each item") {
        return Some(
            "uproot reads the `TString`s of a split `TClonesArray` as one string an \
             entry (ALICE ESD)",
        );
    }
    None
}

#[derive(Debug, Default)]
struct Tally {
    matched: usize,
    unverified: usize,
    /// Matched as sets of leaves, uproot's order not ours.
    loose: usize,
    close: usize,
    groups: usize,
    unsupported: usize,
    /// Branches uproot does not list, read without error.
    unlisted: usize,
    differs: Vec<String>,
    unsupported_why: BTreeMap<String, usize>,
    /// Files uproot cannot read at all: nothing of them is compared.
    uproot_failed: Vec<String>,
    /// Branches uproot misreads, not compared, by why.
    uproot_misreads: BTreeMap<&'static str, usize>,
    /// Remote files not compared: the network failed, for us or uproot.
    skipped: Vec<String>,
    /// Files with `RNTuple`s, which this test does not compare.
    rntuples: Vec<String>,
    /// Files reached that hold trees, compared or not.
    with_trees: usize,
}

fn trees(dir: &Directory, prefix: &str, out: &mut Vec<String>) {
    let mut seen = Vec::new();
    for k in dir.keys() {
        let name = format!("{prefix}{}", k.name());
        if seen.contains(&name) {
            continue;
        }
        seen.push(name.clone());
        match k.class_name() {
            "TTree" | "TNtuple" | "TNtupleD" => out.push(name),
            "TDirectory" | "TDirectoryFile" => {
                if let Ok(sub) = dir.subdir(k.name()) {
                    trees(&sub, &format!("{name}/"), out);
                }
            }
            _ => {}
        }
    }
}

/// What uproot reads of a branch, by tree and branch: its counts and its
/// leaves, or `error` and why.
type Readings = HashMap<(String, String), (String, Vec<String>)>;

/// What uproot reads of every branch of `trees` in `part`; `Err` if it
/// cannot read the file at all.
fn uproot(python: &str, (file, part): (&str, Part), trees: &[String]) -> Result<Readings, String> {
    let mut args = vec![file.to_owned(), entry_stop().to_string()];
    if part.of > 1 {
        args.push(format!("--part={}", part.arg()));
    }
    args.extend(trees.iter().cloned());
    let out = corpus::oracle(python, "uproot_leaves.py", &args).map_err(|why| {
        let last = why.lines().rev().find(|l| !l.trim().is_empty());
        last.unwrap_or("no message").to_owned()
    })?;
    let mut map: Readings = HashMap::new();
    for line in out.lines() {
        let mut it = line.split('\t');
        let (Some(t), Some(b), Some(kind)) = (it.next(), it.next(), it.next()) else {
            continue;
        };
        let rest: Vec<String> = it.map(str::to_owned).collect();
        let key = (t.to_owned(), b.to_owned());
        match kind {
            "counts" => {
                let counts = rest
                    .first()
                    .map(|c| {
                        c.split(' ')
                            .filter(|x| !x.is_empty())
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                map.insert(key.clone(), ("counts".to_owned(), counts));
            }
            "leaves" => {
                let counts = map.remove(&key).map(|(_, c)| c).unwrap_or_default();
                map.insert(
                    key,
                    (
                        counts.join(" "),
                        rest.into_iter().filter(|x| !x.is_empty()).collect(),
                    ),
                );
            }
            _ => {
                map.insert(key, ("error".to_owned(), rest));
            }
        }
    }
    Ok(map)
}

/// What comparing one branch with uproot found.
#[derive(Debug)]
enum Outcome {
    Match,
    /// Matched as a set of leaves, not in uproot's order: nested items.
    Loose,
    /// Items of objects matched to 1e-6 relative, not exactly (packed
    /// floats in them).
    Close,
    Unverified,
    Group,
    Unsupported(String),
    Differs(String),
    /// Not compared, found misread by uproot once read: why.
    UprootMisreads(&'static str),
}

/// The objects of an `edm::RefCore` (or one with an index) in `v`.
fn ref_cores(v: &rhizoid_io::Value, out: &mut Vec<rhizoid_io::Value>) {
    fn object(o: &rhizoid_io::DynObject, out: &mut Vec<rhizoid_io::Value>) {
        if o.class().starts_with("edm::RefCore") {
            out.push(rhizoid_io::Value::Object(Box::new(o.clone())));
            return;
        }
        for base in o.bases() {
            object(base, out);
        }
        for (_, m) in o.members() {
            ref_cores(m, out);
        }
    }
    match v {
        rhizoid_io::Value::Object(o) => object(o, out),
        rhizoid_io::Value::List(items) => items.iter().for_each(|i| ref_cores(i, out)),
        _ => {}
    }
}

/// The leaves of the `edm::RefCore`s of each entry, which uproot misreads.
fn ref_core_leaves(items: &[rhizoid_io::Value]) -> Vec<Vec<Leaf>> {
    let cores = items.iter().map(|v| {
        let mut out = Vec::new();
        ref_cores(v, &mut out);
        rhizoid_io::Value::List(out)
    });
    column_leaves(&rhizoid_io::columnar::Column::Objects(cores.collect())).unwrap_or_default()
}

/// What a collection whose leaves differ from uproot's comes to, where
/// its items may hold `edm::RefCore`s (`refs`, the leaves of each entry's;
/// `items`, how many items each has): its entries that hold none must
/// match, and the others be what uproot's misreading of them makes
/// ([`without_ref_cores`]).
fn ref_core_outcome(
    ours: &[Vec<Leaf>],
    theirs: (&[usize], &[String]),
    (refs, items): (&[Vec<Leaf>], &[usize]),
    tol: f64,
    over_read: bool,
) -> Outcome {
    let kept = without_ref_cores(ours, theirs, refs, items, tol).and_then(
        |(ours, counts, values, items)| {
            compare_leaves(
                &ours,
                &counts,
                &values,
                tol.max(1e-6),
                over_read,
                Some(&items),
            )
        },
    );
    match kept {
        Ok(_) => Outcome::UprootMisreads(REF_CORE),
        Err(why) => Outcome::Differs(why),
    }
}

/// Ours and uproot's leaves (counts and values) of a collection whose
/// items hold `edm::RefCore`s, with the entries that hold one left out of
/// both, once checked as far as uproot's misreading lets them be: there,
/// uproot reads more leaves than ours, and wrong values for the cores'.
/// At such an entry, each of our leaves that is not a core's must be one
/// of uproot's, and uproot's leaves beyond those must be at least as many
/// as the cores' leaves of ours, and at most twice (what uproot was seen to
/// read of them, CMS `MiniAOD` of 2015 and 2016). Else `Err`, why. `refs`:
/// the leaves of each entry's `edm::RefCore`s; `items`, the items of each.
#[expect(clippy::type_complexity, reason = "what compare_leaves takes, again")]
fn without_ref_cores(
    ours: &[Vec<Leaf>],
    (counts, values): (&[usize], &[String]),
    refs: &[Vec<Leaf>],
    items: &[usize],
    tol: f64,
) -> Result<(Vec<Vec<Leaf>>, Vec<usize>, Vec<String>, Vec<usize>), String> {
    if counts.len() != ours.len() {
        return Err(format!(
            "{} entries vs uproot's {}",
            ours.len(),
            counts.len()
        ));
    }
    let tol = tol.max(1e-6);
    let mut out = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut at = 0;
    for (i, (entry, &n)) in ours.iter().zip(counts).enumerate() {
        let theirs = values.get(at..at + n).unwrap_or_default();
        at += n;
        let cores = refs.get(i).map_or(&[][..], Vec::as_slice);
        if cores.is_empty() {
            out.0.push(entry.clone());
            out.1.push(n);
            out.2.extend_from_slice(theirs);
            out.3.push(items.get(i).copied().unwrap_or(0));
            continue;
        }
        // Ours without the cores' leaves.
        let mut rest: Vec<&Leaf> = entry.iter().collect();
        for core in cores {
            if let Some(k) = rest.iter().position(|l| *l == core) {
                rest.remove(k);
            }
        }
        let extra = n.checked_sub(rest.len());
        if !extra.is_some_and(|e| (cores.len()..=2 * cores.len()).contains(&e)) {
            return Err(format!(
                "entry {i}: {} leaves vs uproot's {n}, {} of them of edm::RefCores, which \
                 uproot misreads into {} to {} leaves",
                entry.len(),
                cores.len(),
                cores.len(),
                2 * cores.len()
            ));
        }
        if let Some(leaf) = not_among(&rest, theirs, tol) {
            return Err(format!(
                "entry {i}: ours {leaf:?}, not of an edm::RefCore, which uproot does not have"
            ));
        }
        out.0.push(Vec::new());
        out.1.push(0);
        out.3.push(0);
    }
    Ok(out)
}

/// The first of `ours` that is none of `theirs`, each of theirs taken
/// once; floats last (an integer of theirs, `0`, reads as a float too).
fn not_among<'a>(ours: &[&'a Leaf], theirs: &[String], tol: f64) -> Option<&'a Leaf> {
    let mut order: Vec<&Leaf> = ours.to_vec();
    order.sort_by_key(|l| matches!(l, Leaf::Float(_)));
    let mut used = vec![false; theirs.len()];
    for leaf in order {
        let found = theirs
            .iter()
            .enumerate()
            .position(|(k, th)| !used[k] && leaf.matches(th, tol));
        match found {
            Some(k) => used[k] = true,
            None => return Some(leaf),
        }
    }
    None
}

/// For each entry, whether the collection `b` is a member of the items of
/// holds no items there, by the nearest branch above that reads as its
/// counts; `None` without one.
fn empty_entries(tree: &Tree, b: &Branch, entries: std::ops::Range<u64>) -> Option<Vec<bool>> {
    let mut name = b.unique_name();
    while let Some((up, _)) = name.rsplit_once('.') {
        name = up;
        let Some(parent) = tree.find_branch(name) else {
            continue;
        };
        if !parent.reads_as().contains("(counts)") {
            continue;
        }
        let counts = column_leaves(&tree.read(name, entries).ok()?)?;
        return Some(
            counts
                .iter()
                .map(|c| c.as_slice() == [Leaf::Int(0)])
                .collect(),
        );
    }
    None
}

/// A branch uproot does not list: we must still read it.
fn unlisted(tree: &Tree, tname: &str, b: &Branch, t: &mut Tally) {
    let failed = b.field_type().is_ok()
        && !b.is_group()
        && tree
            .read(b.unique_name(), 0..entry_stop().min(b.len()))
            .is_err();
    if failed {
        t.differs.push(format!(
            "{tname}:{}: read failed (uproot does not list it)",
            b.path()
        ));
    } else {
        t.unlisted += 1;
    }
}

/// The keys uproot lists of tree `tname` that are no path of ours (`all`),
/// but for paths two of ours have: a path that drifts from uproot's would
/// otherwise go uncompared.
fn unmatched_keys(
    theirs: &Readings,
    tname: &str,
    all: &[&Branch],
    alike: &HashSet<&str>,
) -> Vec<String> {
    let ours: HashSet<&str> = all.iter().map(|b| b.path()).collect();
    let mut out: Vec<String> = theirs
        .keys()
        .filter(|(t, p)| t == tname && !ours.contains(p.as_str()) && !alike.contains(p.as_str()))
        .map(|(_, p)| format!("{tname}:{p}: uproot lists it; no branch of ours has its path"))
        .collect();
    out.sort();
    out
}

/// The paths two branches have: uproot keys branches by path, so two
/// siblings of one name are alike to it, and neither is compared.
fn alike_paths<'a>(all: &[&'a Branch]) -> HashSet<&'a str> {
    let mut seen = HashSet::new();
    all.iter()
        .map(|b| b.path())
        .filter(|p| !seen.insert(*p))
        .collect()
}

fn walk<'a>(b: &'a Branch, out: &mut Vec<&'a Branch>) {
    out.push(b);
    for sub in b.branches() {
        walk(sub, out);
    }
}

/// Compares a collection in an object read whole, item by item, with
/// uproot's leaves of it, member by member (`compare_branch`).
fn compare_items(
    tree: &Tree,
    b: &Branch,
    entries: std::ops::Range<u64>,
    (their_counts, values): (&[usize], &[String]),
    (tol, over_read): (f64, bool),
) -> Outcome {
    let items = tree
        .column::<rhizoid_io::Value>(b.unique_name())
        .and_then(|c| c.read(entries.clone()));
    let items = match items {
        Ok(items) => items,
        Err(e) => return Outcome::Differs(format!("read failed: {e}")),
    };
    let per_entry: Vec<usize> = items
        .iter()
        .map(|v| v.as_list().map_or(0, <[rhizoid_io::Value]>::len))
        .collect();
    // Split, items whose class has a `TObject` part have its members as
    // branches of their own, which uproot lists with the others.
    let tobject = b
        .branches()
        .iter()
        .any(|s| s.name() == format!("{}.fUniqueID", b.name()));
    let refs = ref_core_leaves(&items);
    let ours = if tobject {
        object_leaves_with_tobject(&items)
    } else {
        column_leaves(&rhizoid_io::columnar::Column::Objects(items))
    };
    let Some(ours) = ours else {
        return Outcome::Unsupported("kept undecoded".to_owned());
    };
    let compare = |tol| {
        compare_leaves(
            &ours,
            their_counts,
            values,
            tol,
            over_read,
            Some(&per_entry),
        )
    };
    if let Ok(ordered) = compare(tol) {
        return if ordered {
            Outcome::Match
        } else {
            Outcome::Loose
        };
    }
    // The items are objects, which may hold packed floats, read by
    // ROOT's formulas where uproot approximates them: close, reported.
    if let Ok(ordered) = compare(tol.max(1e-6)) {
        return if ordered {
            Outcome::Close
        } else {
            Outcome::Loose
        };
    }
    let counts_match = tree
        .read(b.unique_name(), entries)
        .ok()
        .and_then(|col| column_leaves(&col))
        .is_some_and(|ours| {
            compare_leaves(&ours, their_counts, values, tol, over_read, None).is_ok()
        });
    if counts_match {
        Outcome::Unverified
    } else {
        ref_core_outcome(
            &ours,
            (their_counts, values),
            (&refs, &per_entry),
            tol,
            over_read,
        )
    }
}

/// Compares one branch with uproot's leaves (`counts`, `values`).
fn compare_branch(
    tree: &Tree,
    b: &Branch,
    counts: &str,
    values: &[String],
    over_read: bool,
) -> Outcome {
    if b.is_group() {
        return Outcome::Group;
    }
    let interp = match b.field_type() {
        Ok(i) => i,
        Err(why) => {
            let why = why.to_string();
            return Outcome::Unsupported(why.split(" (").next().unwrap_or_default().to_owned());
        }
    };
    let entries = 0..entry_stop().min(b.len());
    if counts == "error" {
        // We read it, if we can; uproot cannot check it.
        return match tree.read(b.unique_name(), entries) {
            Ok(_) => Outcome::Unverified,
            Err(e) => Outcome::Differs(format!("read failed: {e}")),
        };
    }
    let tol = tolerance(&interp);
    let their_counts: Vec<usize> = counts.split(' ').filter_map(|c| c.parse().ok()).collect();
    // A collection in an object whose items have no branches of their own
    // reads its counts alone, and its items as values. uproot reads one or
    // the other: the items of a collection in an object, member by member
    // (every `first`, then every `second`, where we list item by item, as
    // ROOT's `Scan` shows them), or the counts of a `TClonesArray`, which
    // leave the items unchecked.
    if b.reads_as().contains("(counts), or Value") {
        return compare_items(tree, b, entries, (&their_counts, values), (tol, over_read));
    }
    let col = match tree.read(b.unique_name(), entries.clone()) {
        Ok(c) => c,
        Err(e) => return Outcome::Differs(format!("read failed: {e}")),
    };
    let Some(ours) = column_leaves(&col) else {
        return Outcome::Unsupported("kept undecoded".to_owned());
    };
    let Err(why) = compare_leaves(&ours, &their_counts, values, tol, over_read, None) else {
        return Outcome::Match;
    };
    let Some((counts, kept)) = why
        .contains(": 0 leaves vs uproot's ")
        .then(|| without_empty_entries(tree, b, entries, &ours, &their_counts, values))
        .flatten()
    else {
        return Outcome::Differs(why);
    };
    match compare_leaves(&ours, &counts, &kept, tol, over_read, None) {
        Ok(_) => Outcome::UprootMisreads(EMPTY_ENTRY),
        Err(why) => Outcome::Differs(why),
    }
}

/// uproot's counts and values with those at entries where the collection
/// `b` is a member of the items of holds none, and ours has no leaves,
/// left out: the others must still match.
fn without_empty_entries(
    tree: &Tree,
    b: &Branch,
    entries: std::ops::Range<u64>,
    ours: &[Vec<Leaf>],
    their_counts: &[usize],
    values: &[String],
) -> Option<(Vec<usize>, Vec<String>)> {
    let empty = empty_entries(tree, b, entries)?;
    let (mut counts, mut kept, mut at) = (Vec::new(), Vec::new(), 0);
    for (i, &n) in their_counts.iter().enumerate() {
        let skip = empty.get(i) == Some(&true) && ours.get(i).is_some_and(Vec::is_empty);
        if !skip {
            kept.extend_from_slice(values.get(at..at + n).unwrap_or_default());
        }
        counts.push(if skip { 0 } else { n });
        at += n;
    }
    Some((counts, kept))
}

/// Our leaves of each entry against uproot's: `Ok(true)` if they match in
/// order, `Ok(false)` if only as sets, else where they first do not.
/// `items`: the number of items of each entry of a collection read whole,
/// which uproot lists member by member: ours, item by item, are compared
/// with theirs transposed, and as sets where items are not alike (nested).
fn compare_leaves(
    ours: &[Vec<Leaf>],
    their_counts: &[usize],
    values: &[String],
    tol: f64,
    over_read: bool,
    items: Option<&[usize]>,
) -> Result<bool, String> {
    if their_counts.len() != ours.len() {
        return Err(format!(
            "{} entries vs uproot's {}",
            ours.len(),
            their_counts.len()
        ));
    }
    let mut ordered = true;
    let mut at = 0;
    for (i, (entry, &n)) in ours.iter().zip(their_counts).enumerate() {
        if over_read && i > 0 {
            break;
        }
        let theirs = values.get(at..at + n).unwrap_or_default();
        at += n;
        if !(entry.len() == n || (over_read && entry.len() <= n)) {
            return Err(format!("entry {i}: {} leaves vs uproot's {n}", entry.len()));
        }
        let Some(items) = items else {
            if let Some(j) = entry
                .iter()
                .zip(theirs)
                .position(|(o, th)| !o.matches(th, tol))
            {
                return Err(format!(
                    "entry {i}, leaf {j}: ours {:?}, uproot {}",
                    entry[j], theirs[j]
                ));
            }
            continue;
        };
        // Item `m` member `j` of ours is member `j` item `m` of theirs.
        let m = items.get(i).copied().unwrap_or(0);
        if m > 0 && entry.len() % m == 0 {
            let k = entry.len() / m;
            let transposed = (0..m).all(|item| {
                (0..k).all(|member| {
                    theirs
                        .get(member * m + item)
                        .is_some_and(|th| entry[item * k + member].matches(th, tol))
                })
            });
            if transposed {
                continue;
            }
        }
        // Items not alike: as sets, floats last (an integer of theirs, `0`,
        // reads as a float too, and is an integer's of ours first).
        ordered = false;
        let mut order: Vec<usize> = (0..entry.len()).collect();
        order.sort_by_key(|&j| matches!(entry[j], Leaf::Float(_)));
        let mut used = vec![false; theirs.len()];
        for j in order {
            let o = &entry[j];
            let found = theirs
                .iter()
                .enumerate()
                .position(|(k, th)| !used[k] && o.matches(th, tol));
            match found {
                Some(k) => used[k] = true,
                None => {
                    return Err(format!(
                        "entry {i}, leaf {j}: ours {o:?}, which uproot does not have"
                    ));
                }
            }
        }
    }
    Ok(ordered)
}

/// A file to compare, opened; `None`, noted, when the network fails. Its
/// `RNTuple`s are noted: tests/rntuple.rs compares them.
fn open_noted(path: &str, fname: &str, total: &mut Tally) -> Option<File> {
    let file = match open(path) {
        Ok(file) => file,
        // The server's failure, not ours: in the report, and on.
        Err(e) if e.kind() == rhizoid_io::ErrorKind::Io && path.contains("://") => {
            total.skipped.push(format!("{fname}: {e}"));
            return None;
        }
        Err(e) => unreachable!("{path}: {e}"),
    };
    let ntuples = file
        .keys()
        .filter(|k| k.class_name() == "ROOT::RNTuple")
        .map(|k| k.name().to_owned())
        .collect::<HashSet<_>>()
        .len();
    if ntuples > 0 {
        total.rntuples.push(format!(
            "{fname}: {ntuples} RNTuples (tests/rntuple.rs compares them)"
        ));
    }
    Some(file)
}

/// What uproot reads of `names`; `None`, noted, when it cannot: on the
/// network (skipped), or at all (uproot's failure, not ours).
fn uproot_noted(
    python: &str,
    (path, part): (&str, Part),
    fname: &str,
    names: &[String],
    total: &mut Tally,
) -> Option<Readings> {
    match uproot(python, (path, part), names) {
        Ok(theirs) => Some(theirs),
        Err(why) if path.contains("://") && corpus::uproot_network(&why) => {
            total.skipped.push(format!("{fname}: uproot: {why}"));
            None
        }
        Err(why) => {
            total.uproot_failed.push(format!("{fname}: {why}"));
            None
        }
    }
}

/// Compares the branches of every tree of one file in `part`; returns the
/// report row.
fn compare_file(python: &str, (path, part): (&str, Part), total: &mut Tally) -> Option<String> {
    let start = std::time::Instant::now();
    let fname = path.rsplit('/').next().unwrap_or(path).to_owned();
    let label = if part.of > 1 {
        format!("{fname} (part {})", part.arg())
    } else {
        fname.clone()
    };
    let file = open_noted(path, &fname, total)?;
    let mut names = Vec::new();
    trees(&file.root(), "", &mut names);
    if names.is_empty() {
        return None;
    }
    total.with_trees += 1;
    let theirs = uproot_noted(python, (path, part), &fname, &names, total)?;
    let mut t = Tally::default();
    let mut branches = 0;
    for tname in &names {
        let tree = match file.tree(tname) {
            Ok(tree) => tree,
            Err(e) => {
                t.differs
                    .push(format!("{tname}: cannot open the tree: {e}"));
                continue;
            }
        };
        let mut all = Vec::new();
        for b in tree.branches() {
            walk(b, &mut all);
        }
        all.retain(|b| part.holds(tname, b.path()));
        let alike = alike_paths(&all);
        t.differs
            .extend(unmatched_keys(&theirs, tname, &all, &alike));
        for b in all {
            branches += 1;
            if alike.contains(b.path()) {
                continue;
            }
            let Some((counts, values)) = theirs.get(&(tname.clone(), b.path().to_owned())) else {
                unlisted(&tree, tname, b, &mut t);
                continue;
            };
            if let Some(why) = uproot_misreads(&fname, b) {
                *t.uproot_misreads.entry(why).or_default() += 1;
                continue;
            }
            // ALICE's fixed arrays in split `TClonesArray`s, as `fVertex[3]`.
            let over_read = UPROOT_OVER_READS
                .iter()
                .any(|(f, br, _)| *f == fname && *br == b.name())
                || (fname == "AliESDs.root"
                    && b.name().ends_with(']')
                    && b.reads_as().starts_with("Jagged"));
            match compare_branch(&tree, b, counts, values, over_read) {
                Outcome::Match => t.matched += 1,
                Outcome::Loose => {
                    t.matched += 1;
                    t.loose += 1;
                }
                Outcome::Close => {
                    t.matched += 1;
                    t.close += 1;
                }
                Outcome::Unverified => t.unverified += 1,
                Outcome::Group => t.groups += 1,
                Outcome::Unsupported(why) => {
                    t.unsupported += 1;
                    *t.unsupported_why.entry(why).or_default() += 1;
                }
                Outcome::Differs(d) => t.differs.push(format!("{tname}:{}: {d}", b.path())),
                Outcome::UprootMisreads(why) => *t.uproot_misreads.entry(why).or_default() += 1,
            }
        }
    }
    let row = format!(
        "| {label} | {} | {branches} | {} | {} | {} | {} | {} |",
        names.len(),
        t.groups,
        t.matched,
        t.unsupported,
        t.differs.len(),
        start.elapsed().as_secs()
    );
    total.add(t, &label);
    Some(row)
}

impl Tally {
    /// Adds a file's tally to the total.
    fn add(&mut self, t: Self, fname: &str) {
        self.matched += t.matched;
        self.unverified += t.unverified;
        self.loose += t.loose;
        self.close += t.close;
        self.groups += t.groups;
        self.unsupported += t.unsupported;
        self.unlisted += t.unlisted;
        self.differs
            .extend(t.differs.into_iter().map(|d| format!("{fname}: {d}")));
        for (k, v) in t.unsupported_why {
            *self.unsupported_why.entry(k).or_default() += v;
        }
        for (k, v) in t.uproot_misreads {
            *self.uproot_misreads.entry(k).or_default() += v;
        }
    }
}

fn render(rows: &[String], total: &Tally) -> String {
    let mut report = String::from(
        "# Corpus coverage\n\n| file | trees | branches | groups | match | unsupported | differ | seconds |\n|---|---|---|---|---|---|---|---|\n",
    );
    for row in rows {
        let _ = writeln!(report, "{row}");
    }
    let _ = writeln!(
        report,
        "\n**{} branches match uproot, {} not supported yet, {} differ** ({} groups of sub-branches hold no values of their own; {} more are read without error where uproot cannot read them, or gives only their counts; {} that uproot does not list are read without error; {} of the matches are collections of nested items, matched as sets of leaves, as uproot orders them otherwise; {} are items of objects matched to 1e-6 relative only, as packed floats).\n",
        total.matched,
        total.unsupported,
        total.differs.len(),
        total.groups,
        total.unverified,
        total.unlisted,
        total.loose,
        total.close
    );
    for (heading, files) in [
        ("Files not compared: the network failed", &total.skipped),
        ("RNTuples, not compared here", &total.rntuples),
    ] {
        if !files.is_empty() {
            let _ = writeln!(report, "## {heading}\n");
            for f in files {
                let _ = writeln!(report, "- {f}");
            }
            let _ = writeln!(report);
        }
    }
    if !total.uproot_failed.is_empty() {
        let _ = writeln!(report, "## Files uproot cannot read, not compared\n");
        for f in &total.uproot_failed {
            let _ = writeln!(report, "- {f}");
        }
        let _ = writeln!(report);
    }
    for (heading, ours) in [
        ("Branches uproot misreads, not compared", false),
        ("What rhizoid cannot hold, not compared", true),
    ] {
        let rows: Vec<_> = total
            .uproot_misreads
            .iter()
            .filter(|(why, _)| why.starts_with("ours: ") == ours)
            .collect();
        if rows.is_empty() {
            continue;
        }
        let _ = writeln!(report, "## {heading}\n");
        for (why, n) in rows {
            let _ = writeln!(report, "- {n} × {}", why.trim_start_matches("ours: "));
        }
        let _ = writeln!(report);
    }
    let _ = writeln!(report, "## Not supported yet\n");
    for (why, n) in &total.unsupported_why {
        let _ = writeln!(report, "- {n} × {why}");
    }
    let _ = writeln!(
        report,
        "\n## Known uproot errors (our values checked against uproot's valid part)\n"
    );
    for (f, b, why) in UPROOT_OVER_READS {
        let _ = writeln!(report, "- {f} `{b}`: {why}");
    }
    let _ = writeln!(
        report,
        "\nPacked floats (`Float16_t`, `Double32_t`) and floats inside objects are compared to 1e-6 relative: we use ROOT's formulas (`aint / factor + min`), uproot an approximation."
    );
    if !total.differs.is_empty() {
        let _ = writeln!(report, "\n## Differences\n");
        for d in &total.differs {
            let _ = writeln!(report, "- {d}");
        }
    }
    report
}

/// A file of the corpus: on disk, or where a URL says. Its objects may
/// nest deep (geometries): read as deep as they go, on threads of
/// rhizoid's own.
fn open(path: &str) -> rhizoid_io::Result<File> {
    let options = ReadOptions::new().deep_threads(true);
    #[cfg(all(feature = "http", feature = "xrootd"))]
    if path.contains("://") {
        return File::open_url(path, options);
    }
    File::open(path, options)
}

/// The files to compare: the URLs of the list `RHIZOID_CORPUS_LIST`
/// names, or the `.root` files of `RHIZOID_CORPUS`.
fn files() -> Option<Vec<(String, Part)>> {
    remote_list().or_else(|| {
        corpus::root_files().map(|files| {
            files
                .iter()
                .map(|p| (p.to_string_lossy().into_owned(), Part::WHOLE))
                .collect()
        })
    })
}

/// With `RHIZOID_CORPUS_REQUIRED`, also fails when it compared no file of
/// those with trees, or when the network failed for too many
/// (`support/corpus.rs`).
#[test]
fn corpus_matches_uproot() {
    let (Some(files), Some(python)) = (files(), corpus::oracle_python()) else {
        return;
    };
    let mut total = Tally::default();
    let rows: Vec<String> = files
        .iter()
        .filter_map(|(p, part)| compare_file(&python, (p, *part), &mut total))
        .collect();
    let report = render(&rows, &total);
    let out = std::env::var("RHIZOID_CORPUS_REPORT").map_or_else(
        |_| std::env::temp_dir().join("corpus-report.md"),
        PathBuf::from,
    );
    std::fs::write(&out, &report).expect("write report");
    // The differences in the message too: a job's log is kept where its
    // report may not be.
    assert!(
        total.differs.is_empty(),
        "{} branches differ from uproot; see {}:\n{}",
        total.differs.len(),
        out.display(),
        total.differs.join("\n")
    );
    // A file uproot cannot read is not compared at all: not a pass.
    assert!(
        total.uproot_failed.is_empty(),
        "uproot could not read {} files; see {}",
        total.uproot_failed.len(),
        out.display()
    );
    corpus::check_compared(files.len(), total.with_trees, rows.len(), &total.skipped);
}

/// The URLs of `RHIZOID_CORPUS_LIST`, which only a build with the features
/// `http` and `xrootd` reads: without them every file would count as left
/// out by the network.
fn remote_list() -> Option<Vec<(String, Part)>> {
    let urls = corpus::list();
    #[cfg(not(all(feature = "http", feature = "xrootd")))]
    assert!(
        urls.is_none(),
        "RHIZOID_CORPUS_LIST names remote files, which this test reads with the features http \
         and xrootd: build it with --features http,xrootd"
    );
    urls
}

#[cfg(test)]
mod ref_cores {
    use super::*;

    fn strings(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    /// A member dropped by us, in a collection with no `edm::RefCore`,
    /// differs: nothing of uproot's misreading of cores excuses it.
    #[test]
    fn a_dropped_member_without_ref_cores_differs() {
        let ours = vec![vec![Leaf::Int(1), Leaf::Int(2)]];
        let values = strings(&["1", "2", "3"]);
        let outcome = ref_core_outcome(&ours, (&[3], &values), (&[vec![]], &[1]), 0.0, false);
        assert!(
            matches!(&outcome, Outcome::Differs(why) if why == "entry 0: 2 leaves vs uproot's 3"),
            "{outcome:?}"
        );
        // A wrong value equal to one of an `edm::RefCore` elsewhere is
        // not excused either.
        let ours = vec![
            vec![Leaf::Int(2), Leaf::Int(273)],
            vec![Leaf::Int(7), Leaf::Int(2)],
        ];
        let refs = vec![vec![Leaf::Int(2), Leaf::Int(273)], vec![]];
        let values = strings(&["9", "9", "9", "7", "5"]);
        let outcome = ref_core_outcome(&ours, (&[3, 2], &values), (&refs, &[1, 1]), 0.0, false);
        assert!(matches!(outcome, Outcome::Differs(_)), "{outcome:?}");
    }

    /// Where an entry holds cores, uproot's more leaves and its values of
    /// them are excused, but not a leaf of ours that is not a core's and
    /// that uproot does not have, nor more leaves than the cores explain.
    #[test]
    fn only_what_ref_cores_explain_is_excused() {
        let ours = vec![
            vec![Leaf::Float(6.5), Leaf::Int(2), Leaf::Int(273)],
            vec![Leaf::Int(4)],
        ];
        let refs = vec![vec![Leaf::Int(2), Leaf::Int(273)], vec![]];
        let compare = |values: &[&str], counts: &[usize]| {
            ref_core_outcome(
                &ours,
                (counts, &strings(values)),
                (&refs, &[1, 1]),
                0.0,
                false,
            )
        };
        let excused = compare(&["6.5", "0", "0", "9", "4"], &[4, 1]);
        assert!(matches!(excused, Outcome::UprootMisreads(_)), "{excused:?}");
        // Our 6.5 is not a core's: uproot must have it.
        let wrong = compare(&["6.0", "0", "0", "9", "4"], &[4, 1]);
        assert!(
            matches!(&wrong, Outcome::Differs(w) if w.contains("ours Float(6.5)")),
            "{wrong:?}"
        );
        // Five more leaves than ours that are not cores', for two leaves
        // of cores: a member dropped.
        let dropped = compare(&["6.5", "0", "0", "9", "9", "9", "4"], &[6, 1]);
        assert!(matches!(dropped, Outcome::Differs(_)), "{dropped:?}");
        // An entry with no core is compared whole.
        let other = compare(&["6.5", "0", "0", "9", "5"], &[4, 1]);
        assert!(matches!(other, Outcome::Differs(_)), "{other:?}");
    }
}
