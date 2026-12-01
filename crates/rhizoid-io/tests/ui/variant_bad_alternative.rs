use rhizoid_io::Root;

#[derive(Root)]
enum Shape {
    Radius(f32),
    Shared(std::rc::Rc<f32>),
}

fn main() {}
