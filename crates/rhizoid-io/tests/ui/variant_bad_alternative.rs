use rhizoid_io::Variant;

#[derive(Variant)]
enum Shape {
    Radius(f32),
    Shared(std::rc::Rc<f32>),
}

fn main() {}
