use rhizoid_io::Root;

#[derive(Root)]
#[root(clas = "Event")]
struct Event {
    #[root(renam = "fRun")]
    run: i32,
}

fn main() {}
