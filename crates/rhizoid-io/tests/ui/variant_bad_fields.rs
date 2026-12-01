use rhizoid_io::Root;

#[derive(Root)]
enum Shape {
    Empty,
    Point(f32, f32),
    Named { name: String },
    Radius(f32),
}

fn main() {}
