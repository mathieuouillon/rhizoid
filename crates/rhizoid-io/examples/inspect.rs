//! Prints what a file holds: keys, branches with their types, fields.
//!
//! ```text
//! cargo run -p rhizoid-io --example inspect -- FILE
//! ```

#![expect(clippy::print_stdout, reason = "an example")]

use rhizoid_io::{Directory, File, ReadOptions, Result};

fn inspect(dir: &Directory, depth: usize) -> Result<()> {
    for key in dir.keys() {
        let name = format!("{};{}", key.name(), key.cycle());
        println!("{:depth$}{name}  {}", "", key.class_name());
        let deeper = depth + 4;
        match key.class_name() {
            "TDirectory" | "TDirectoryFile" if depth < 64 => inspect(&dir.subdir(&name)?, deeper)?,
            "TTree" | "TNtuple" | "TNtupleD" => {
                let tree = dir.tree(&name)?;
                println!("{:deeper$}{} entries", "", tree.len());
                for b in tree.readable_branches() {
                    println!("{:deeper$}{}: {}", "", b.unique_name(), b.field_type()?);
                }
            }
            "ROOT::RNTuple" => {
                let nt = dir.rntuple(&name)?;
                println!("{:deeper$}{} entries", "", nt.len());
                for f in nt.fields() {
                    println!("{:deeper$}{}: {}", "", f.name(), f.type_name());
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn main() -> Result<()> {
    let path = std::env::args_os().nth(1).unwrap_or_else(|| {
        concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/root_dirs.root").into()
    });
    // Any file: objects that nest deep are read on threads of rhizoid's own.
    let file = File::open(path, ReadOptions::new().deep_threads(true))?;
    for d in file.diagnostics() {
        println!("warning: {}", d.message());
    }
    inspect(&file.root(), 0)
}
