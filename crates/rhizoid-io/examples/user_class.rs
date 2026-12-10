//! A class of your own: written with its description, alone and in a tree,
//! read back by a later version of it, and written in that version too.
//!
//! ```text
//! cargo run -p rhizoid-io --example user_class
//! ```

#![expect(clippy::print_stdout, reason = "an example")]

use rhizoid_io::columnar::Jagged;
use rhizoid_io::objects::Object;
use rhizoid_io::{File, FileWriter, ReadOptions, Root, TreeOptions, UpdateOptions, WriteOptions};

/// `class Hit : public TObject { Int_t fId; Float_t fE[3]; ClassDef(Hit, 1) };`
#[derive(Root, Clone, Debug, PartialEq)]
#[root(class = "Hit", version = 1, rename_all = "root")]
struct Hit {
    #[root(base)]
    object: Object,
    id: i32,
    e: [f32; 3],
}

/// The class two years later: an energy renamed, a member added.
#[derive(Root, Debug, PartialEq)]
#[root(class = "Hit", version = 2, rename_all = "root")]
struct HitV2 {
    #[root(base)]
    object: Object,
    id: i64,
    #[root(alias = "fE")]
    energy: [f64; 3],
    comment: String,
}

/// The same, by someone who forgot to change the version.
#[derive(Root)]
#[root(class = "Hit", version = 1, rename_all = "root")]
struct Forgot {
    #[root(base)]
    object: Object,
    id: i32,
    comment: String,
}

#[derive(Root)]
struct Event {
    run: i32,
    hits: Vec<Hit>,
}

fn hit(id: u8) -> Hit {
    Hit {
        object: Object::default(),
        id: i32::from(id),
        e: [1.0, 2.0, f32::from(id)],
    }
}

fn main() -> rhizoid_io::Result<()> {
    let path = std::env::temp_dir().join("rhizoid-example-user-class.root");
    let f = FileWriter::create(&path, WriteOptions::new())?;
    f.put("best", &hit(7))?;
    let mut t = f.tree::<Event>("Events", TreeOptions::new())?;
    for run in 0..5 {
        let hits = (0..run).map(hit).collect();
        t.fill(&Event {
            run: i32::from(run),
            hits,
        })?;
    }
    t.finish()?;
    f.finish()?;

    let info = Hit::streamer_info()?;
    println!("{} checksum {:#x}", info.class_name(), info.checksum());

    let file = File::open(&path, ReadOptions::new())?;
    println!("as written: {:?}", file.get::<Hit>("best")?);
    println!("as version 2: {:?}", file.get::<HitV2>("best")?);

    let tree = file.tree("Events")?;
    let ids = tree.column::<Jagged<i32>>("hits.fId")?.read(..)?;
    println!("one member: {:?}", ids.iter().collect::<Vec<_>>());
    for e in tree.rows::<Event>()? {
        let e = e?;
        println!("run {}: {} hits", e.run, e.hits.len());
    }

    // A file has one layout for each version of a class.
    let forgot = Forgot {
        object: Object::default(),
        id: 8,
        comment: "which version?".to_owned(),
    };
    // On an error the update is aborted, not dropped by `?`: dropped, what it
    // appended would stay past the end of the file until the next update.
    let f = FileWriter::update(&path, UpdateOptions::new())?;
    match f.put("new", &forgot) {
        Ok(()) => f.finish()?,
        Err(e) => {
            println!("refused: {e}");
            f.abort()?;
        }
    }

    let new = HitV2 {
        object: Object::default(),
        id: 8,
        energy: [0.5, 1.0, 1.5],
        comment: "version 2".to_owned(),
    };
    let f = FileWriter::update(&path, UpdateOptions::new())?;
    f.put("new", &new)?;
    f.finish()?;
    let file = File::open(&path, ReadOptions::new())?;
    println!(
        "version 2, as written: {}",
        file.get::<HitV2>("new")? == new
    );
    println!(
        "version 1, as it was: {}",
        file.get::<Hit>("best")? == hit(7)
    );
    Ok(())
}
