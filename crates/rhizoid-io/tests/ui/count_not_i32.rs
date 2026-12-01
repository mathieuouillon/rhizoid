use rhizoid_io::Root;

#[derive(Root)]
struct Event {
    n: f64,
    #[root(count = n)]
    pt: Vec<f32>,
}

fn main() {}
