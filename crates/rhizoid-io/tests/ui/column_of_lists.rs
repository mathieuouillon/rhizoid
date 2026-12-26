use rhizoid_io::{File, ReadOptions};

fn main() {
    let file = File::open("f.root", ReadOptions::new()).unwrap();
    let tree = file.tree("t").unwrap();
    let _ = tree.column::<Vec<String>>("names");
    let _ = tree.column::<Vec<Vec<f32>>>("hits");
    let _ = tree.column::<Option<f32>>("pt");
    let _ = tree.read_columns::<(Vec<[f32; 3]>,)>(["xyz"], ..);
    let _ = tree.read_columns::<Vec<f32>>(["pt"], ..);
}
