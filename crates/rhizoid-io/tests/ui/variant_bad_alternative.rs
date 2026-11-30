use rhizoid_io::Variant;

#[derive(Variant)]
enum Shape {
    Radius(f32),
    Points(Vec<f32>),
}

fn main() {}
