use rhizoid_io::Root;

#[derive(Root)]
struct Event {
    #[root(count = n)]
    pt: Vec<f32>,
    n: i32,
}

fn main() {}
