//! A class of your own: written with its description, alone and in a tree,
//! and read back by a later version of it.
//!
//! ```text
//! cargo run -p rhizoid-io --example user_class
//! ```

#![expect(clippy::print_stdout, reason = "an example")]

use rhizoid_io::columnar::Jagged;
use rhizoid_io::objects::Object;
use rhizoid_io::{File, RootObject, Row};

/// `class Hit : public TObject { Int_t fId; Float_t fE[3]; ClassDef(Hit, 1) };`
#[derive(RootObject, Clone, Debug, PartialEq)]
#[root(class = "Hit", version = 1, rename_all = "root")]
struct Hit {
    #[root(base)]
    object: Object,
    id: i32,
    e: [f32; 3],
}

/// The class two years later: an energy renamed, a member added.
#[derive(RootObject, Debug)]
#[root(class = "Hit", version = 2, rename_all = "root")]
struct HitV2 {
    #[root(base)]
    object: Object,
    id: i64,
    #[root(alias = "fE")]
    energy: [f64; 3],
    comment: String,
}

#[derive(Row)]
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
    rhizoid_io::create(&path, |f| {
        f.put("best", &hit(7))?;
        let mut t = f.tree::<Event>("Events")?;
        for run in 0..5 {
            let hits = (0..run).map(hit).collect();
            t.fill(&Event {
                run: i32::from(run),
                hits,
            })?;
        }
        t.finish()
    })?;

    let info = Hit::streamer_info();
    println!("{} checksum {:#x}", info.class_name(), info.checksum());

    let file = File::open(&path)?;
    println!("as written: {:?}", file.get::<Hit>("best")?);
    println!("as version 2: {:?}", file.get::<HitV2>("best")?);

    let tree = file.tree("Events")?;
    let ids = tree.branch::<Jagged<i32>>("hits.fId")?.read(..)?;
    println!("one member: {:?}", ids.iter().collect::<Vec<_>>());
    for e in tree.rows::<Event>()? {
        let e = e?;
        println!("run {}: {} hits", e.run, e.hits.len());
    }
    Ok(())
}
