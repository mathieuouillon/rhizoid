use rhizoid_io::Root;

#[derive(Root)]
struct Event {
    #[root(rename = "fX")]
    x: i32,
    #[root(rename = "fX")]
    y: i32,
}

fn main() {}
