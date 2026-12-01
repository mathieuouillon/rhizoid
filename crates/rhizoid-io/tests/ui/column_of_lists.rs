fn main() {
    let tree = rhizoid_io::File::open("f.root").unwrap().tree("t").unwrap();
    let _ = tree.column::<Vec<f32>>("pt");
    let _ = tree.read_columns::<(Vec<f32>,)>(["pt"], ..);
}
