use rhizoid_io::{FileWriter, WriteOptions};

#[derive(rhizoid_io::Root)]
struct Event {
    run: i32,
}

fn main() -> rhizoid_io::Result<()> {
    let f = FileWriter::create("o.root", WriteOptions::new())?;
    let mut w = f.tree::<Event>("t", rhizoid_io::tree::TreeOptions::new())?;
    w.finish()?;
    // A finished writer is consumed: it fills no more.
    w.fill(&Event { run: 1 })
}
