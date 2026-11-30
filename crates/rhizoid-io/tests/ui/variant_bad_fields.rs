use rhizoid_io::Variant;

#[derive(Variant)]
enum Shape {
    Empty,
    Point(f32, f32),
    Named { name: String },
    Radius(f32),
}

fn main() {}
