use rhizoid_io::Root;

#[derive(Root)]
struct Node {
    value: f32,
    next: Option<Box<Node>>,
}

#[derive(Root)]
enum Tree {
    Leaf(f32),
    Branch(Vec<Self>),
}

fn main() {}
