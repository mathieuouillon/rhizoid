use rhizoid_io::Variant;

#[derive(Variant)]
#[variant(rename = "Other")]
enum Shape {
    Radius(f32),
}

fn main() {}
