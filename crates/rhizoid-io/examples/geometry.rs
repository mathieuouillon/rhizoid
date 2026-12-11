//! A geometry (`TGeoManager`) written by ROOT: volumes, their shapes, and
//! nodes that point to their volume and to the volume they are in. An
//! object pointed to more than once is read once, the other pointers
//! references to it.
//!
//! ```text
//! cargo run -p rhizoid-io --example geometry
//! ```

#![expect(clippy::print_stdout, reason = "an example")]

use rhizoid_io::objects::Named;
use rhizoid_io::{DynObject, File, ObjectIndex, ReadOptions, Result, Root};

/// Written by ROOT (`tests/cross/root_geometry.C`).
const PATH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/root_geometry.root");

/// A typed model of the geometry: its top volume, its nodes, and the
/// volume each is in.
#[derive(Root, Debug)]
#[root(class = "TGeoManager")]
struct Geometry {
    #[root(rename = "fMasterVolume")]
    top: Volume,
}

#[derive(Root, Debug)]
#[root(class = "TGeoVolume")]
struct Volume {
    #[root(base)]
    named: Named,
    #[root(rename = "fNodes")]
    nodes: Nodes,
}

#[derive(Root, Debug)]
#[root(class = "TObjArray")]
struct Nodes {
    #[root(rename = "fObjects")]
    items: Vec<Node>,
}

#[derive(Root, Debug)]
#[root(class = "TGeoNodeMatrix")]
struct Node {
    #[root(base)]
    base: GeoNode,
}

#[derive(Root, Debug)]
#[root(class = "TGeoNode")]
struct GeoNode {
    #[root(base)]
    named: Named,
    #[root(rename = "fMother")]
    mother: Option<Mother>,
}

/// The volume a node is in: `TGeoVolume` again, by its name alone, so that
/// `Volume` does not hold itself.
#[derive(Root, Debug)]
#[root(class = "TGeoVolume")]
struct Mother {
    #[root(base)]
    named: Named,
}

/// Prints the nodes in `volume`, and theirs, each with its volume.
fn walk(index: &ObjectIndex<'_>, volume: &DynObject, depth: usize) -> Result<()> {
    for node in index.items(volume, "fNodes")? {
        let placed = index.follow(node, "fVolume")?;
        let mother = index.follow(node, "fMother")?;
        println!(
            "{:depth$}{} in {}: volume {}{}",
            "",
            node.str("fName")?,
            mother.str("fName")?,
            placed.str("fName")?,
            placed.id().map_or_else(String::new, |id| format!(" #{id}"))
        );
        walk(index, placed, depth + 4)?;
    }
    Ok(())
}

fn main() -> Result<()> {
    // A geometry's volumes and nodes nest deeper than a thread's stack
    // may hold: read them on threads of rhizoid's own.
    let file = File::open(PATH, ReadOptions::new().deep_threads(true))?;
    let geometry = file.get_dyn("geometry")?;
    let index = geometry.index();

    for volume in index.items(&geometry, "fVolumes")? {
        let shape = index.follow(volume, "fShape")?;
        println!("{}: {}", volume.str("fName")?, shape.class());
    }

    // Tube_1 and Tube_2 print the same id: one object.
    let top = index.follow(&geometry, "fMasterVolume")?;
    println!("{}:", top.str("fName")?);
    walk(&index, top, 4)?;

    // A node points to the volume around it: a copy would hold itself.
    match geometry.expanded() {
        Err(e) => println!("expanded() refuses it: {e}"),
        Ok(_) => return Err(rhizoid_io::Error::custom("expanded() copied a cycle")),
    }
    // A typed model holds copies, and such a pointer as null.
    let typed: Geometry = file.get("geometry")?;
    for node in &typed.top.nodes.items {
        let mother = node.base.mother.as_ref().map(|m| m.named.name());
        println!(
            "typed: {} in {mother:?} (null: the world holds the node)",
            node.base.named.name()
        );
    }
    Ok(())
}
