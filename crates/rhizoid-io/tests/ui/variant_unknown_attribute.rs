use rhizoid_io::Root;

#[derive(Root)]
#[root(rename = "Other")]
enum Shape {
    Radius(f32),
}

fn main() {}
