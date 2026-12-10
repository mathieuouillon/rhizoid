//! Fills a histogram, with the statistics ROOT keeps, writes it, and prints
//! it as ROOT's statistics box would.
//!
//! ```text
//! cargo run -p rhizoid-io --example histogram
//! ```

#![expect(clippy::print_stdout, reason = "an example")]

use rhizoid_io::objects::{Axis, Hist1};
use rhizoid_io::{File, FileWriter, ReadOptions, WriteOptions};

const BINS: u16 = 20;
const LOW: f64 = -4.0;
const HIGH: f64 = 4.0;

/// The cell of `x`: 0 is the underflow, `BINS + 1` the overflow.
fn cell(x: f64) -> usize {
    (0..BINS)
        .take_while(|i| x >= LOW + (HIGH - LOW) * f64::from(*i) / f64::from(BINS))
        .count()
        + usize::from(x >= HIGH)
}

fn main() -> rhizoid_io::Result<()> {
    // Numbers that look normal: sums of uniform ones.
    let mut state = 0x9E37_79B9_7F4A_7C15_u64;
    let mut uniform = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        f64::from(u8::try_from(state >> 56).unwrap_or(0)) / 256.0
    };

    let mut cells = vec![0.0; usize::from(BINS) + 2];
    let (mut n, mut sum, mut sum2) = (0.0, 0.0, 0.0);
    for _ in 0..10_000 {
        let x = (0..12).map(|_| uniform()).sum::<f64>() - 6.0;
        cells[cell(x)] += 1.0;
        if (LOW..HIGH).contains(&x) {
            n += 1.0;
            sum += x;
            sum2 += x * x;
        }
    }

    let axis = Axis::uniform(BINS.into(), LOW, HIGH)?.with_title("x");
    let mut h = Hist1::<f64>::new("h", "normal, nearly", axis).with_values_flow(cells)?;
    let s = h.stats_mut();
    s.entries = 10_000.0;
    (s.tsumw, s.tsumw2, s.tsumwx, s.tsumwx2) = (n, n, sum, sum2);

    let path = std::env::temp_dir().join("rhizoid-example-histogram.root");
    let f = FileWriter::create(&path, WriteOptions::new())?;
    f.put("h", &h)?;
    f.finish()?;

    let h: Hist1<f64> = File::open(&path, ReadOptions::new())?.get("h")?;
    let s = h.stats();
    let mean = s.tsumwx / s.tsumw;
    let rms = (s.tsumwx2 / s.tsumw - mean * mean).sqrt();
    println!("{} ({})", h.title(), path.display());
    println!("entries {}  mean {mean:.4}  std dev {rms:.4}", s.entries);
    let most = h.values().iter().copied().fold(1.0, f64::max);
    for (value, edge) in h.values().iter().zip(h.edges()) {
        let stars = (0..60).filter(|i| f64::from(*i) < 60.0 * value / most);
        println!("{edge:6.2} {value:6} {}", "*".repeat(stars.count()));
    }
    Ok(())
}
