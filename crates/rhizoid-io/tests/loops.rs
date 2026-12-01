//! Arrays of objects counted by a member (type code 501): `TH2Poly` and
//! splines, from ROOT (`tests/cross/root_loops.C`), read and written back.
//! With `RHIZOID_ROOT`, ROOT reads what is written.

use std::path::Path;

use rhizoid_io::{DynObject, File, Value};

fn open() -> File {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/root_loops.root");
    File::open(path).expect("open")
}

fn objects<'o>(object: &'o DynObject, member: &str) -> Vec<&'o DynObject> {
    let list = object.get(member).and_then(Value::as_list).expect(member);
    list.iter()
        .map(|v| v.as_object().expect("an object"))
        .collect()
}

#[test]
fn objects_one_after_another_are_read() {
    let file = open();
    for (name, class) in [("s3", "TSplinePoly3"), ("s5", "TSplinePoly5")] {
        let spline = file.get_dyn(name).expect(name);
        let knots = objects(&spline, "fPoly");
        assert!(knots.iter().all(|k| k.class() == class));
        let at: Vec<(f64, f64)> = knots
            .iter()
            .map(|k| (k.f64("fX").expect("fX"), k.f64("fY").expect("fY")))
            .collect();
        assert_eq!(at, [(0.0, 0.0), (1.0, 1.0), (2.0, 4.0), (3.0, 9.0)]);
    }
    let poly = file.get_dyn("poly").expect("poly");
    let cells = objects(&poly, "fCells");
    assert_eq!(cells.len(), 16);
    assert!(cells.iter().all(|c| c.class() == "TList"));
    let bins = cells[0].get("fObjects").and_then(Value::as_list);
    let bins = bins.expect("a list");
    assert_eq!(bins[0].as_object().expect("a bin").class(), "TH2PolyBin");
    assert!(file.diagnostics().is_empty(), "{:?}", file.diagnostics());
}

#[test]
fn they_are_written_back() {
    let file = open();
    let path = std::env::temp_dir().join(format!("rhizoid-loops-{}.root", std::process::id()));
    rhizoid_io::create(&path, |f| {
        for name in ["s3", "s5", "poly"] {
            f.put(name, &file.get_dyn(name)?)?;
        }
        // As many objects as the member says.
        let mut wrong = file.get_dyn("s3")?;
        wrong.set("fPoly", Value::List(Vec::new()));
        let e = f.put("wrong", &wrong).expect_err("no knots");
        assert_eq!(e.kind(), rhizoid_io::ErrorKind::InvalidInput, "{e}");
        Ok::<_, rhizoid_io::Error>(())
    })
    .expect("write");
    let back = File::open(&path).expect("open");
    for name in ["s3", "s5"] {
        let raw = |f: &File| f.root().read_raw(name).expect(name);
        assert_eq!(raw(&back), raw(&file), "{name}");
    }
    assert_eq!(
        back.get_dyn("poly").expect("back"),
        file.get_dyn("poly").expect("poly")
    );
    if let Ok(root) = std::env::var("RHIZOID_ROOT") {
        let run = std::process::Command::new(root)
            .args(["-b", "-q", "-l", "-e"])
            .arg(format!(
                "TFile f(\"{}\"); auto p = f.Get<TH2Poly>(\"poly\"); auto s = f.Get<TSpline3>(\"s3\"); \
                 printf(\"%d %g %g %g;\", p->GetNumberOfBins(), p->GetBinContent(2), \
                 s->Eval(2), f.Get<TSpline5>(\"s5\")->Eval(3));",
                path.display()
            ))
            .output()
            .expect("run root");
        let stderr = String::from_utf8_lossy(&run.stderr);
        assert!(
            !stderr.contains("Error") && !stderr.contains("Warning"),
            "{stderr}"
        );
        let out = String::from_utf8_lossy(&run.stdout);
        assert!(out.contains("3 3 4 9;"), "{out}");
    }
    std::fs::remove_file(&path).ok();
}
