//! Objects that are not decoded, written at another place than they were read
//! from. Their bytes may name a class or an object by its place in the key:
//! what is read of them must be what was read before, or the write refused.
//!
//! The fixture is ROOT's (`tests/cross/root_undecoded_moved.C`). What is
//! written is read back with decoders of its classes, and, with
//! `RHIZOID_ROOT`, by ROOT with their dictionary, which must say the same and
//! complain of nothing.

#![cfg(feature = "derive")]

mod support {
    #[path = "../support/aclic.rs"]
    pub(crate) mod aclic;
    #[path = "../support/temp_dir.rs"]
    pub(crate) mod temp_dir;
}

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use rhizoid_io::columnar::Column;
use rhizoid_io::streamer::Decoders;
use rhizoid_io::{
    DynObject, ErrorKind, File, FileWriter, IfExists, ObjectIndex, ReadOptions, Result, Root,
    TreeOptions, Undecoded, Value,
};
use support::aclic::{BuildDir, slashes};
use support::temp_dir::TempDir;

/// What is read of each object of the fixture.
const OBJECTS: [(&str, &[&str]); 17] = [
    ("plain", &["TObjString:before", "plain 42"]),
    ("alone", &["TNamed:before", "pair TObjString:one null"]),
    (
        "within",
        &["TNamed:before", "pair TObjString:one TObjString:two"],
    ),
    ("tag", &["TObjString:before", "pair TObjString:one null"]),
    (
        "object",
        &["TNamed:target", "pair TNamed:target(#0) TNamed:target(#0)"],
    ),
    ("many", &[]),
    (
        "grows",
        &[
            "pair TObjString:one null",
            "TObjString:a",
            "TObjString:b",
            "pair TObjString:b(#2) null",
        ],
    ),
    (
        "twice",
        &[
            "pair TObjString:one TObjString:two",
            "TNamed:between",
            "pair TObjString:one TObjString:two",
        ],
    ),
    (
        "inside",
        &["pair TObjString:one(#1) null", "TObjString:one"],
    ),
    ("histogram", &["pair TObjString:one TObjString:two"]),
    (
        "box",
        &[
            "pair TObjString:in TObjString:in2",
            "pair TObjString:to null",
            "pair TObjString:many null",
            "pair TObjString:two0 null",
            "pair TObjString:two1 null",
        ],
    ),
    (
        "held",
        &[
            "bare 1 TObjString:m0 TObjString:m1",
            "bare 2 TObjString:m2 null",
            "bare 3 TObjString:l0 null",
            "bare 4 TObjString:l1 TObjString:l2",
            "bare 5 TObjString:t0 TObjString:t1",
            "bare 6 TObjString:t2 null",
        ],
    ),
    (
        "table",
        &["TObjString:before", "table 500 1832859495223525376"],
    ),
    ("bare", &["pair MvBare:MvBare MvBare:MvBare"]),
    ("owner", &["MvOwner:owner after MvOwner:owner(#0)"]),
    ("self", &["pair MvPair:MvPair(#0) null"]),
    ("whole", &["pair TObjString:one TObjString:two"]),
];

/// Those that say classes by their places at most: written anywhere.
const MOVED: [&str; 8] = [
    "plain",
    "alone",
    "within",
    "tag",
    "twice",
    "histogram",
    "box",
    "held",
];

/// Those with a number that is the place of something: a class and what it is.
const REFUSED: [(&str, &str); 7] = [
    ("object", "where an object of class TNamed was"),
    ("many", "where an object of class TObjString was"),
    ("grows", "where an object of class TObjString was"),
    ("table", "where an object of class TObjString was"),
    ("bare", "where the class MvBare was named"),
    ("owner", "where an object of class MvOwner was"),
    ("self", "where an object of class MvPair was"),
];

/// The trees of the fixture whose user info is written anywhere, and the
/// others, but for `t_own`.
const TREES: [&str; 4] = ["t_plain", "t_alone", "t_within", "t_tag"];
const TREES_REFUSED: [&str; 2] = ["t_object", "t_many"];

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_undecoded_moved.root")
}

fn open() -> File {
    File::open(fixture()).expect("open")
}

fn read(key: &str) -> DynObject {
    open().get_dyn(key).expect(key)
}

/// The lines of the object `key` of the fixture.
fn before(key: &str) -> Vec<String> {
    let of = |name: &str| {
        let found = OBJECTS.iter().find(|(key, _)| *key == name).expect(name);
        found.1.iter().map(|&l| l.to_owned()).collect::<Vec<_>>()
    };
    let many = || {
        let strings = (0..20).map(|i| format!("TObjString:s{i:03}"));
        let pair = "pair TObjString:s010(#10) TObjString:s011(#11)".to_owned();
        strings.chain([pair]).collect()
    };
    match (key, key.strip_prefix("t_")) {
        ("many", _) => many(),
        (_, None) => of(key),
        (_, Some(name)) => {
            let rows = "rows 300".to_owned();
            let items = match name {
                "many" => many(),
                "within" => of("whole"),
                _ => of(name),
            };
            std::iter::once(rows).chain(items).collect()
        }
    }
}

/// The lines of a list, with one item more before the others.
fn after(first: &str, lines: &[String]) -> Vec<String> {
    let moved = lines.iter().map(|line| {
        let mut parts = line.split("(#");
        let mut out = parts.next().unwrap_or_default().to_owned();
        for part in parts {
            let (at, rest) = part.split_once(')').expect("a place");
            let next = at.parse::<usize>().expect("a number") + 1;
            write!(out, "(#{next}){rest}").expect("written");
        }
        out
    });
    std::iter::once(first.to_owned()).chain(moved).collect()
}

/// Decoders of the classes of the fixture that it does not describe.
fn decoders() -> Decoders {
    let object = |class: &str, members: Vec<(&str, Value)>| {
        let object = DynObject::new(class);
        let object = members.into_iter().fold(object, |o, (n, v)| o.with(n, v));
        Ok(Value::from(object))
    };
    Decoders::new()
        .register("MvPlain", move |r| {
            let header = r.read_header()?;
            let a = r.read_i32()?;
            r.finish(header)?;
            object("MvPlain", vec![("fA", a.into())])
        })
        .register("MvPair", move |r| {
            let header = r.read_header()?;
            let (first, second) = (r.read_pointer()?, r.read_pointer()?);
            r.finish(header)?;
            object("MvPair", vec![("fFirst", first), ("fSecond", second)])
        })
        .register("MvBare", move |r| {
            let a = r.read_i32()?;
            let (first, second) = (r.read_pointer()?, r.read_pointer()?);
            let members = vec![("fA", a.into()), ("fFirst", first), ("fSecond", second)];
            object("MvBare", members)
        })
        .register("MvTable", move |r| {
            let header = r.read_header()?;
            let n = usize::try_from(r.read_i32()?).expect("a size");
            let values = r.read_array("int", n)?;
            r.finish(header)?;
            object("MvTable", vec![("fV", values)])
        })
        .register("MvNumbers", move |r| {
            let header = r.read_header()?;
            let n = usize::try_from(r.read_i32()?).expect("a size");
            let values = r.read_array("double", n)?;
            r.finish(header)?;
            object("MvNumbers", vec![("fV", values)])
        })
}

fn items(list: &DynObject) -> &[Value] {
    list.get("fObjects")
        .and_then(Value::as_list)
        .unwrap_or_default()
}

fn text<'o>(o: &'o DynObject, member: &str) -> Option<&'o str> {
    o.get(member).and_then(Value::as_str)
}

/// A pointer, as the `say` of the macro prints it: what it is to, and which of
/// `list`.
fn say(index: &ObjectIndex<'_>, to: Option<&Value>, list: &[Value]) -> String {
    let to = to.unwrap_or(&Value::Null);
    if to.is_null() {
        return " null".to_owned();
    }
    let Some(o) = index.resolve(to) else {
        return format!(" {to}, not found");
    };
    let string = text(o, "fString");
    let which = list.iter().position(|item| {
        let item = index.resolve(item).expect("an object");
        // ROOT finds a string by what it says.
        std::ptr::eq(item, o) || string.is_some() && text(item, "fString") == string
    });
    let name = string.or(text(o, "fName")).unwrap_or(o.class());
    let which = which.map(|at| format!("(#{at})")).unwrap_or_default();
    format!(" {}:{name}{which}", o.class())
}

fn item(index: &ObjectIndex<'_>, value: &Value, list: &[Value]) -> String {
    let Some(o) = index.resolve(value) else {
        return format!("{value}");
    };
    let say = |member: &str| say(index, o.get(member), list);
    let sum = |what: &str| {
        let values = o.get("fV").and_then(Value::as_array).expect("numbers");
        let sum = values.to_f64_vec().iter().fold(0_u64, |all, v| {
            all.wrapping_mul(31).wrapping_add(v.to_bits())
        });
        format!("{what} {} {sum}", values.len())
    };
    match o.class() {
        "MvPlain" => format!("plain {}", o.get("fA").expect("a number")),
        "MvPair" => format!("pair{}{}", say("fFirst"), say("fSecond")),
        "MvBare" => {
            let a = o.get("fA").expect("a number");
            format!("bare {a}{}{}", say("fFirst"), say("fSecond"))
        }
        "MvTable" => sum("table"),
        "MvNumbers" => sum("numbers"),
        "MvOwner" => {
            let pair = o.get("fPair").and_then(|p| index.resolve(p));
            let first = pair.and_then(|p| p.get("fFirst"));
            let after = text(o, "fAfter").expect("a string");
            let to = self::say(index, first, list);
            format!("{} {after}{to}", self::say(index, Some(value), &[]).trim())
        }
        _ => self::say(index, Some(value), &[]).trim().to_owned(),
    }
}

/// What is read of the object `key`: of each item of its list, or of each
/// thing in it that is not described. As the `look` of the macro prints it.
fn look(path: &Path, key: &str) -> Vec<String> {
    let options = ReadOptions::new().decoders(decoders());
    let file = options.open(path).expect("open");
    let value = file.get::<Value>(key).expect(key);
    assert!(file.diagnostics().is_empty(), "{:?}", file.diagnostics());
    let index = value.index();
    let object = value.as_object().expect("an object");
    let list = |o: &DynObject| -> Vec<String> {
        let all = items(o);
        all.iter().map(|v| item(&index, v, all)).collect()
    };
    let alone = |values: &[&Value]| -> Vec<String> {
        values.iter().map(|v| item(&index, v, &[])).collect()
    };
    let each = |member: &str| object.get(member).and_then(Value::as_list).expect("items");
    let member = |member: &str| object.get(member).and_then(Value::as_object);
    match object.class() {
        "TList" => list(object),
        "TTree" => {
            let tree = file.tree(key).expect("tree");
            let x = tree.column::<i32>("x").expect("x");
            let x = x.read(..).expect("read").into_iter().take(300);
            let good = x.zip(0..).filter(|&(x, e)| x == 7 * e).count();
            let rows = std::iter::once(format!("rows {good}"));
            rows.chain(list(member("fUserInfo").expect("a list")))
                .collect()
        }
        "TH1F" => list(member("fFunctions").expect("a list")),
        "MvBox" => {
            let own = ["fIn", "fTo"].map(|m| object.get(m).expect(m));
            let more = each("fMany").iter().chain(each("fTwo"));
            alone(&own.into_iter().chain(more).collect::<Vec<_>>())
        }
        "MvHeld" => {
            let to = each("fTo").iter().filter_map(Value::as_list).flatten();
            let all = each("fMany").iter().chain(each("fLoop")).chain(to);
            alone(&all.collect::<Vec<_>>())
        }
        _ => alone(&[&value]),
    }
}

/// The files written by a test, and what must be read of them.
struct Judge {
    dir: TempDir,
    files: usize,
    looks: Vec<(String, PathBuf, String, Vec<String>)>,
}

impl Judge {
    fn new(tag: &str) -> Self {
        Self {
            dir: TempDir::new(&format!("undecoded-{tag}")),
            files: 0,
            looks: Vec::new(),
        }
    }

    /// The path of a new file.
    fn path(&mut self) -> PathBuf {
        self.files += 1;
        self.dir.path(&format!("{}.root", self.files))
    }

    /// A copy of the fixture, to update.
    fn copy(&mut self) -> PathBuf {
        let to = self.path();
        std::fs::copy(fixture(), &to).expect("copy");
        to
    }

    /// The object `key` of `path` is what is `expected`.
    fn reads(&mut self, what: &str, path: &Path, key: &str, expected: &[String]) {
        assert_eq!(look(path, key), expected, "{what}");
        let look = (
            what.to_owned(),
            path.to_owned(),
            key.to_owned(),
            expected.to_vec(),
        );
        self.looks.push(look);
    }

    /// Puts `object` under `key` in a new file, where it is `expected`.
    fn puts(&mut self, what: &str, key: &str, object: &DynObject, expected: &[String]) {
        let to = self.path();
        put(&to, key, object).expect(what);
        self.reads(what, &to, key, expected);
    }

    /// Asks ROOT, if there is one, of all at once.
    fn end(self) {
        let Ok(root) = std::env::var("RHIZOID_ROOT") else {
            return;
        };
        let build = BuildDir::new("undecoded");
        let cross = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/cross");
        let mut run = std::process::Command::new(root);
        run.args(["-b", "-q", "-l", "-e", &build.set_build_dir()]);
        let script = cross.join("root_undecoded_moved.C");
        run.args(["-e", &format!(".L {}+", slashes(&script))]);
        for (_, path, key, _) in &self.looks {
            run.args(["-e", &format!("look(\"{}\", \"{key}\")", slashes(path))]);
        }
        let run = run.output().expect("run root");
        let [out, err] = [&run.stdout, &run.stderr].map(|b| String::from_utf8_lossy(b));
        let looks = out.split("\nLOOK\n").skip(1).map(|look| {
            let lines = look.lines().filter_map(|l| l.strip_prefix("SAYS "));
            lines.map(str::to_owned).collect::<Vec<_>>()
        });
        let looks: Vec<_> = looks.collect();
        for ((what, _, _, expected), said) in self.looks.iter().zip(&looks) {
            assert_eq!(said, expected, "ROOT, of {what}: {err}");
        }
        assert_eq!(looks.len(), self.looks.len(), "{err}");
        assert!(
            run.status.success(),
            "ROOT ended with {}: {err}",
            run.status
        );
        for line in err.lines() {
            assert!(
                !line.contains("Error") && !line.contains("Warning"),
                "{err}"
            );
        }
    }
}

fn put(to: &Path, key: &str, object: &DynObject) -> Result<()> {
    let f = FileWriter::create(to).expect("create");
    f.put(key, object)?;
    f.finish()
}

fn update(path: &Path, change: impl FnOnce(&FileWriter) -> Result<()>) -> Result<()> {
    let f = FileWriter::update(path).expect("update");
    change(&f)?;
    f.finish()
}

/// `done` was refused, for what `why` says.
fn refused<T>(what: &str, done: Result<T>, why: &str) -> String {
    let e = done.err().unwrap_or_else(|| unreachable!("{what}: done"));
    assert_eq!(e.kind(), ErrorKind::Unsupported, "{what}: {e}");
    let e = e.to_string();
    assert!(e.contains(why), "{what}: {e}");
    e
}

fn named(name: &str) -> Value {
    DynObject::new("TNamed")
        .with("fName", name)
        .with("fTitle", "")
        .into()
}

fn string(text: &str) -> Value {
    DynObject::new("TObjString").with("fString", text).into()
}

fn list(items: Vec<Value>) -> DynObject {
    DynObject::new("TList").with("fObjects", Value::List(items))
}

/// `list` with other items.
fn with_items(mut list: DynObject, change: impl FnOnce(&mut Vec<Value>)) -> DynObject {
    let mut all = items(&list).to_vec();
    change(&mut all);
    list.set("fObjects", Value::List(all));
    list.set("fOptions", Value::Null);
    list
}

/// The part of the object `key` that is not decoded, the last of its list.
fn undecoded(key: &str) -> Value {
    let kept = match open().get::<Value>(key).expect(key) {
        Value::Object(o) => items(&o).last().expect("an item").clone(),
        whole => whole,
    };
    assert!(matches!(kept, Value::Opaque { .. }), "{key}: {kept:?}");
    kept
}

/// The same, made again from its bytes.
fn again(value: &Value) -> Value {
    let Value::Opaque { class, bytes } = value else {
        unreachable!("undecoded")
    };
    Value::Opaque {
        class: class.clone(),
        bytes: Undecoded::from(bytes.to_vec()),
    }
}

/// ROOT and the decoders read the fixture alike.
#[test]
fn the_fixture_is_read() {
    let mut j = Judge::new("fixture");
    let trees = TREES.into_iter().chain(TREES_REFUSED);
    for key in OBJECTS.iter().map(|(key, _)| *key).chain(trees) {
        j.reads(key, &fixture(), key, &before(key));
    }
    j.end();
}

/// Put back under its name, an object is where it was, and what names a place
/// in it finds the same: in another file, in a directory, in its own file.
#[test]
fn objects_are_put_back_under_their_name() {
    let mut j = Judge::new("same");
    let stay = REFUSED.iter().map(|(key, _)| *key);
    // Of `grows`, the encoder names a class again that something undecoded
    // names, and what follows moves.
    for key in MOVED.into_iter().chain(stay).filter(|&key| key != "grows") {
        let (object, expected) = (read(key), before(key));
        j.puts(key, key, &object, &expected);
        let within = format!("dir/{key}");
        j.puts(&within, &within, &object, &expected);
        let to = j.copy();
        update(&to, |f| f.put(key, &object)).expect(key);
        j.reads(&format!("{key}, updated"), &to, key, &expected);
    }
    refused(
        "grows",
        put(&j.path(), "grows", &read("grows")),
        "where an object of class TObjString was",
    );
    j.end();
}

/// Under a longer name, or with an item more before the others, a class said
/// by its place is said by its new one, and a number that may point to an
/// object is refused.
#[test]
fn objects_are_put_elsewhere() {
    let mut j = Judge::new("elsewhere");
    for key in MOVED {
        let name = format!("{key}_longer");
        let expected = before(key);
        j.puts(&name, &name, &read(key), &expected);
        let to = j.copy();
        update(&to, |f| f.put(&name, &read(key))).expect(key);
        j.reads(&format!("{name}, updated"), &to, &name, &expected);
        if read(key).class() != "TList" {
            continue;
        }
        for (first, line) in [
            (named("new"), "TNamed:new"),
            (string("new"), "TObjString:new"),
        ] {
            let object = with_items(read(key), |items| items.insert(0, first));
            let what = format!("{key} after {line}");
            j.puts(&what, key, &object, &after(line, &expected));
        }
    }
    let mut histogram = read("histogram");
    histogram.set("fTitle", "a longer title");
    j.puts("title", "histogram", &histogram, &before("histogram"));
    for (key, why) in REFUSED {
        let to = j.path();
        let e = refused(key, put(&to, &format!("{key}_longer"), &read(key)), why);
        assert!(e.contains(&format!("in key `{key}_longer`")), "{e}");
        assert!(e.contains("`copy_from`"), "{e}");
        let more = with_items(read(key), |items| items.insert(0, named("new")));
        refused(key, put(&to, key, &more), why);
    }
    j.end();
}

/// What a number points to is known by itself, not by where it is or how it
/// looks: another object at its place is not it, and it may be changed.
#[test]
fn objects_pointed_to_are_known() {
    let mut j = Judge::new("known");
    let why = "where an object of class TObjString was";
    let swapped = with_items(read("many"), |items| items.swap(5, 10));
    refused("swapped", put(&j.path(), "many", &swapped), why);
    let replaced = with_items(read("many"), |items| items[10] = string("s010"));
    refused("replaced", put(&j.path(), "many", &replaced), why);
    let behind = with_items(read("many"), |items| items.swap(19, 5));
    let mut expected = before("many");
    expected.swap(19, 5);
    j.puts("others swapped", "many", &behind, &expected);

    let changed = |list: &mut Vec<Value>, member: &str, to: &str| {
        let Value::Object(first) = &mut list[0] else {
            unreachable!("an object")
        };
        first.set(member, to);
    };
    let object = with_items(read("object"), |l| changed(l, "fName", "tarGET"));
    let line = |l: &String| l.replace("target", "tarGET");
    let expected: Vec<_> = before("object").iter().map(line).collect();
    j.puts("another name", "object", &object, &expected);
    // The owner of what points to it, longer after it.
    let owner = with_items(read("owner"), |l| changed(l, "fAfter", "much longer"));
    let expected = ["MvOwner:owner much longer MvOwner:owner(#0)".to_owned()];
    j.puts("owner", "owner", &owner, &expected);
    j.end();
}

/// Every read has its own objects: a part of one put into another of the same
/// layout points to nothing there.
#[test]
fn parts_of_two_reads_are_not_mixed() {
    let mut j = Judge::new("mixed");
    let swap = |key: &str| {
        with_items(read(key), |items| {
            *items.last_mut().expect("an item") = undecoded(key);
        })
    };
    for key in ["object", "many"] {
        let why = "is not known to be there";
        refused(key, put(&j.path(), key, &swap(key)), why);
    }
    for key in ["within", "tag"] {
        j.puts(key, key, &swap(key), &before(key));
    }
    j.end();
}

/// A part put into another object takes along the classes it names, and needs
/// those named before it.
#[test]
fn parts_are_put_into_other_objects() {
    let mut j = Judge::new("into");
    for key in ["plain", "alone", "within", "whole"] {
        let object = list(vec![named("new"), undecoded(key)]);
        let line = before(key).pop().expect("a line");
        j.puts(key, "new", &object, &["TNamed:new".to_owned(), line]);
    }
    let tag = list(vec![named("new"), undecoded("tag")]);
    let why = "says the class TObjString by where an object before it named it, and nothing \
               written before it names TObjString: write it after an object of that class";
    refused("tag", put(&j.path(), "new", &tag), why);
    // By an object that is written, and by one that is not decoded either.
    let line = || "pair TObjString:one null".to_owned();
    let tag = list(vec![string("new"), undecoded("tag")]);
    let expected = ["TObjString:new".to_owned(), line()];
    j.puts("after a string", "new", &tag, &expected);
    let tag = list(vec![undecoded("alone"), undecoded("tag")]);
    j.puts("after another", "new", &tag, &[line(), line()]);
    for key in ["object", "many", "table", "self"] {
        let object = list(vec![named("new"), undecoded(key)]);
        let why = "is not known to be there";
        refused(key, put(&j.path(), "new", &object), why);
    }
    // In the user info of its tree, a number that may be of a branch is taken
    // for a number, as is one of the list.
    let info = |file: &File| {
        let tree = file.get_dyn("t_own").expect("tree");
        let info = tree.get("fUserInfo").and_then(Value::as_object);
        info.expect("a list").clone()
    };
    let why = "where an object of class TBranch was";
    refused("branch", put(&j.path(), "new", &info(&open())), why);
    j.end();
}

/// Bytes made into a value again do not know where they are from: they are
/// written if they name no class by its place, as the numbers they then are.
#[test]
fn values_made_again_from_their_bytes() {
    let mut j = Judge::new("again");
    let made = |key: &str| {
        with_items(read(key), |items| {
            let last = items.last_mut().expect("an item");
            let made = again(last);
            assert_eq!(made, *last);
            *last = made;
        })
    };
    for key in ["within", "tag"] {
        let why = "whose bytes say a class by its place in the key they are from, which is not \
                   known: they were made into a value again (`Undecoded::from`)";
        // At the same place too.
        refused(key, put(&j.path(), key, &made(key)), why);
    }
    for key in ["plain", "alone", "table"] {
        j.puts(key, &format!("{key}_longer"), &made(key), &before(key));
    }
    // As the refusal of numbers says, but only where it helps.
    let advice = "make the value again from its bytes";
    let mut says = |key: &str| {
        let done = put(&j.path(), &format!("{key}_longer"), &read(key));
        refused(key, done, "").contains(advice)
    };
    assert!(says("table"));
    assert!(!says("bare"));
    j.end();
}

#[derive(Root)]
struct X {
    x: i32,
}
#[derive(Root)]
struct Y {
    y: i32,
}

/// Rows after those of the tree `key`.
fn extend(f: &FileWriter, key: &str, rows: i32, options: TreeOptions) -> Result<()> {
    let mut t = f.tree::<X>(key, options.if_exists(IfExists::Extend))?;
    for i in 300..300 + rows {
        t.fill(&X { x: 7 * i })?;
    }
    t.finish()
}

fn add_branch(f: &FileWriter, key: &str) -> Result<()> {
    let mut t = f.tree::<Y>(key, TreeOptions::new().if_exists(IfExists::AddBranches))?;
    for y in 0..300 {
        t.fill(&Y { y })?;
    }
    t.finish()
}

/// Extends the tree `key` of copies of `from`, gives it a branch, merges it
/// with itself, and puts it under another name: its user info stays what it
/// is.
fn change_tree(j: &mut Judge, from: &Path, key: &str, expected: &[String]) {
    let copy = |j: &mut Judge| {
        let to = j.path();
        std::fs::copy(from, &to).expect("copy");
        to
    };
    for (what, rows, options) in [
        ("no rows", 0, TreeOptions::new()),
        ("3 rows", 3, TreeOptions::new()),
        (
            "20 clusters",
            200,
            TreeOptions::new().cluster_entries(10).title("a title"),
        ),
    ] {
        let to = copy(j);
        update(&to, |f| extend(f, key, rows, options)).expect(what);
        j.reads(&format!("{key}, {what} more"), &to, key, expected);
    }
    let to = copy(j);
    update(&to, |f| add_branch(f, key)).expect(key);
    j.reads(&format!("{key}, a branch more"), &to, key, expected);
    let to = copy(j);
    let (name, tree) = (
        format!("{key}_longer"),
        File::open(from).expect("open").get_dyn(key).expect(key),
    );
    update(&to, |f| f.put(&name, &tree)).expect(key);
    j.reads(&name, &to, &name, expected);
    let one = j.path();
    let f = FileWriter::create(&one).expect("create");
    f.copy_from(&File::open(from).expect("open"), key)
        .expect("copy");
    f.finish().expect("finish");
    for n in [1, 2, 3] {
        let to = j.path();
        rhizoid_io::merge(vec![&one; n], &to).expect(key);
        j.reads(&format!("{key}, {n} merged"), &to, key, expected);
    }
}

/// A tree written again keeps what is in its user info, or is refused before
/// it takes a row.
#[test]
fn trees_written_again_keep_their_user_info() {
    let mut j = Judge::new("trees");
    for key in TREES {
        change_tree(&mut j, &fixture(), key, &before(key));
    }
    for key in TREES_REFUSED {
        let why = "that is not decoded holds the number";
        let writer = |j: &mut Judge| FileWriter::update(j.copy()).expect("update");
        let extend = TreeOptions::new().if_exists(IfExists::Extend);
        let add = TreeOptions::new().if_exists(IfExists::AddBranches);
        let done = [
            writer(&mut j).tree::<X>(key, extend).map(drop),
            writer(&mut j).tree::<Y>(key, add).map(drop),
        ];
        for done in done {
            let e = refused(key, done, why);
            assert!(e.contains("write these to a new tree"), "{e}");
            assert!(e.contains("`copy_from`"), "{e}");
        }
        let to = j.copy();
        update(&to, |f| f.put(key, &read(key))).expect(key);
        j.reads(&format!("{key}, put back"), &to, key, &before(key));
    }
    // Its numbers are those of its branch and of the list they are in.
    let to = j.copy();
    update(&to, |f| extend(f, "t_own", 3, TreeOptions::new())).expect("t_own");
    j.end();
}

/// Numbers of which few are the same: xorshift64.
fn random() -> impl FnMut() -> f64 {
    let mut state = 0x9E37_79B9_7F4A_7C15_u64;
    move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let mantissa = u32::try_from(state >> 32).expect("32 bits");
        let low = u32::try_from(state & 0xFFFF_FFFF).expect("32 bits");
        (f64::from(mantissa) + f64::from(low) / 4_294_967_296.0) / 4_294_967_296.0
    }
}

/// A table of numbers is data, wherever it is: doubles just above 2 look like
/// the byte count of an object, and what follows one like the tag of a class.
#[test]
fn tables_of_random_numbers_are_written_anywhere() {
    let mut j = Judge::new("random");
    let mut next = random();
    let uniform = (0..10_000).map(|_| 10.0 * next()).collect::<Vec<_>>();
    let gauss = (0..15_000).map(|_| (0..12).map(|_| next()).sum::<f64>() - 6.0);
    let gauss: Vec<f64> = gauss.map(|x| 5.0 * x).collect();
    let table = |values: &[f64]| {
        let mut own = vec![0, 1];
        let n = i32::try_from(values.len()).expect("few");
        own.extend_from_slice(&n.to_be_bytes());
        own.extend(values.iter().flat_map(|v| v.to_be_bytes()));
        let count = u32::try_from(own.len()).expect("small") | 0x4000_0000;
        let bytes = [&count.to_be_bytes(), own.as_slice()].concat();
        Value::Opaque {
            class: "MvNumbers".to_owned(),
            bytes: bytes.into(),
        }
    };
    let looks_like = |values: &[f64]| {
        let bytes: Vec<u8> = values.iter().flat_map(|v| v.to_be_bytes()).collect();
        let counts = bytes.chunks(8).filter(|v| {
            let [count, tag] = [0, 4].map(|at| {
                let word = v[at..at + 4].first_chunk().expect("4 bytes");
                u32::from_be_bytes(*word)
            });
            count >> 30 == 1 && (count & 0x3FFF_FFFF) < 80_000 && tag >> 31 == 1
        });
        counts.count()
    };
    assert!(looks_like(&uniform) > 10);
    assert!(looks_like(&gauss) > 10);
    let made = j.copy();
    let object = list(vec![named("before"), table(&uniform), table(&gauss)]);
    let mut tree = read("t_plain");
    let mut info = tree.get("fUserInfo").and_then(Value::as_object);
    let info = info.take().expect("a list").clone();
    let info = with_items(info, |items| *items = self::items(&object).to_vec());
    tree.set("fUserInfo", info);
    update(&made, |f| {
        f.put("numbers", &object)?;
        f.put("t_numbers", &tree)
    })
    .expect("put");
    let expected = look(&made, "numbers");
    assert!(expected[1].starts_with("numbers 10000 "));
    j.reads("made", &made, "numbers", &expected);
    let read = File::open(&made).expect("open").get_dyn("numbers");
    let read = read.expect("numbers");
    let undecoded = |v: &&Value| matches!(v, Value::Opaque { .. });
    assert_eq!(items(&read).iter().filter(undecoded).count(), 2);
    j.puts("numbers", "numbers", &read, &expected);
    j.puts("longer", "numbers_longer", &read, &expected);
    let rows = std::iter::once("rows 300".to_owned()).chain(expected);
    change_tree(&mut j, &made, "t_numbers", &rows.collect::<Vec<_>>());
    j.end();
}

/// The header of an object, and the start of the string after it, look like the
/// places of others: these are not taken for pointers, whatever is there.
#[test]
fn headers_of_objects_are_no_pointers() {
    let mut j = Judge::new("headers");
    // Strings that take 30 bytes each: one of the lists has an object at any
    // place there is.
    for pad in 0..30 {
        let first = "f".repeat(pad);
        let strings = (0..40).map(|i| format!("s{i:03}"));
        let mut items = vec![named(&first)];
        items.extend(strings.clone().map(|s| string(&s)));
        items.push(undecoded("alone"));
        let made = j.path();
        put(&made, "list", &list(items)).expect("made");
        let read = File::open(&made).expect("open").get_dyn("list");
        let read = read.expect("list");
        let mut expected = vec![format!("TNamed:{first}")];
        expected.extend(strings.map(|s| format!("TObjString:{s}")));
        expected.push("pair TObjString:one null".to_owned());
        let what = format!("after {pad}");
        j.puts(&what, "list_longer", &read, &expected);
    }
    j.end();
}

/// The elements of an `RNTuple`'s field that ROOT streams are each a buffer:
/// what is not decoded names what is in its own, and is written as such.
#[test]
fn elements_of_an_rntuple_are_put_under_keys() {
    let mut j = Judge::new("elements");
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_ntuple_undecoded.root");
    let file = File::open(path).expect("open");
    let nt = file.rntuple("nt").expect("nt");
    let Column::Objects(lists) = nt.read("list", ..).expect("list") else {
        unreachable!("objects")
    };
    assert_eq!(lists.len(), 3);
    for (e, read) in lists.iter().enumerate() {
        let class = ["TNamed", "TObjString"][e % 2];
        let read = read.as_object().expect("a list");
        let all = items(read);
        assert!(matches!(all, [_, _, Value::Opaque { .. }]), "{all:?}");
        // The key is before them, so they are not where they were: with a first
        // object that is shorter by as much, the target is.
        let mut there = 0;
        for n in 0..200 {
            let first = "f".repeat(n);
            let mut all = all.to_vec();
            let Value::Object(object) = &mut all[0] else {
                unreachable!("an object")
            };
            object.set(["fName", "fString"][e % 2], first.as_str());
            let object = with_items(read.clone(), |items| *items = all);
            let to = j.path();
            let done = put(&to, "list", &object);
            if done.is_ok() {
                there += 1;
                let expected = [
                    format!("{class}:{first}"),
                    format!("{class}:target"),
                    format!("pair {class}:target(#1) {class}:last"),
                ];
                j.reads(&format!("element {e}"), &to, "list", &expected);
            } else {
                refused(
                    "moved",
                    done,
                    &format!("where an object of class {class} was"),
                );
            }
        }
        assert_eq!(there, 1, "element {e}");
    }
    j.end();
}

/// The entries of a branch count places from their own start, in a basket.
#[test]
fn entries_of_a_branch_are_put_under_keys() {
    let mut j = Judge::new("rows");
    let boxes = open().tree("rows").expect("tree");
    let boxes = boxes.column::<Value>("box").expect("a branch");
    let boxes = boxes.read(..).expect("read");
    assert_eq!(boxes.len(), 3);
    for (e, row) in boxes.iter().enumerate() {
        let expected = [
            format!("pair TObjString:in{e} TObjString:in"),
            "pair TObjString:to TObjString:to2".to_owned(),
            "pair TObjString:two0 null".to_owned(),
        ];
        let object = row.as_object().expect("a box");
        // The last points into the second one, which moves.
        let why = "where an object of class MvPair was";
        refused("row", put(&j.path(), "row", object), why);
        let mut object = object.clone();
        let two = object.get("fTwo").and_then(Value::as_list).expect("two");
        let two = vec![two[0].clone(), two[0].clone()];
        object.set("fTwo", Value::List(two));
        let twice = expected[2].clone();
        let expected: Vec<_> = expected.into_iter().chain([twice]).collect();
        j.puts(&format!("row {e}"), "row", &object, &expected);
    }
    j.end();
}

/// A struct of the caller's with a value.
#[derive(Root)]
#[root(class = "TList")]
struct Typed {
    #[root(rename = "fObjects")]
    objects: Value,
}

/// A value in a typed object is the same as it is.
#[test]
fn typed_objects_keep_what_their_values_name() {
    let mut j = Judge::new("typed");
    let typed = |key: &str| open().get::<Typed>(key).expect(key);
    let put = |to: &Path, key: &str, typed: &Typed| {
        let f = FileWriter::create(to).expect("create");
        f.put(key, typed)?;
        f.finish()
    };
    for key in ["plain", "alone", "within", "tag", "object", "many"] {
        let to = j.path();
        put(&to, key, &typed(key)).expect(key);
        j.reads(key, &to, key, &before(key));
        let (to, name) = (j.path(), format!("{key}_longer"));
        let done = put(&to, &name, &typed(key));
        if ["object", "many"].contains(&key) {
            refused(key, done, "is not known to be there");
        } else {
            done.expect(key);
            j.reads(&name, &to, &name, &before(key));
        }
    }
    j.end();
}

/// A key that is copied keeps its bytes, and its length.
#[test]
fn copies_are_as_they_were() {
    let mut j = Judge::new("copies");
    let (whole, copied) = (j.path(), j.path());
    rhizoid_io::compact(fixture(), &whole).expect("compact");
    let f = FileWriter::create(&copied).expect("create");
    let trees = TREES.into_iter().chain(TREES_REFUSED);
    let keys = OBJECTS.iter().map(|(key, _)| *key).chain(trees);
    let keys: Vec<&str> = keys.collect();
    for key in &keys {
        f.copy_from(&open(), key).expect(key);
    }
    f.finish().expect("finish");
    for key in keys {
        j.reads(&format!("{key}, compacted"), &whole, key, &before(key));
        j.reads(&format!("{key}, copied"), &copied, key, &before(key));
    }
    j.end();
}
