use rhizoid_io::Root;
use rhizoid_io::columnar::Owned;

#[derive(Root)]
struct Node {
    value: f32,
    next: Owned<Node>,
}

#[derive(Root)]
enum Tree {
    Leaf(f32),
    Branch(Vec<Self>),
}

fn main() {}
