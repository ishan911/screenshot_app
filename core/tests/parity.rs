//! The Rust frame judging against screens.py's own numbers on real frames
//! (tools/shots_parity.py writes them). Skipped unless SCREENS_PARITY_DIR is set.

use screens_core::shots;
use serde_json::Value;
use std::path::PathBuf;

fn close(rust: f32, py: f64, rel: f32, abs: f32) -> bool {
    let py = py as f32;
    (rust - py).abs() <= abs.max(py.abs() * rel)
}

#[test]
fn matches_screens_py() {
    let Ok(dir) = std::env::var("SCREENS_PARITY_DIR") else {
        eprintln!("SCREENS_PARITY_DIR not set: skipped");
        return;
    };
    let dir = PathBuf::from(dir);
    let expected: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("expected.json")).unwrap()).unwrap();
    let mut worst = (0.0f32, String::new());
    let mut checked = 0;
    for (name, e) in expected.as_object().unwrap() {
        if name.starts_with('_') {
            continue;
        }
        let img = image::open(dir.join(name)).unwrap();
        let f = shots::Frame::of(&img);
        let st = &e["stats"];
        for (key, got, rel, abs) in [
            ("brightness", f.stats.brightness, 0.02, 1.0),
            ("contrast", f.stats.contrast, 0.03, 1.0),
            ("colour", f.stats.colour, 0.03, 1.0),
            ("detail", f.stats.detail, 0.08, 0.4),
            ("flat", f.stats.flat, 0.05, 0.02),
        ] {
            let py = st[key].as_f64().unwrap();
            assert!(close(got, py, rel, abs), "{name} {key}: rust {got} python {py}");
            let d = (got - py as f32).abs() / (py.abs() as f32).max(1.0);
            if d > worst.0 {
                worst = (d, format!("{name} {key}"));
            }
        }
        assert_eq!(f.reason, e["reason"].as_str(), "{name} reason ({:?})", f.stats);
        let fp: Vec<f32> = e["fp"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap() as f32).collect();
        assert!(shots::mean_diff(&f.fp, &fp) < 2.0, "{name} fingerprint differs by {}", shots::mean_diff(&f.fp, &fp));
        checked += 1;
    }
    for p in expected["_pairs"].as_array().unwrap() {
        let a = shots::shift_thumb(&image::open(dir.join(p["a"].as_str().unwrap())).unwrap());
        let b = shots::shift_thumb(&image::open(dir.join(p["b"].as_str().unwrap())).unwrap());
        let py = p["shifted"].as_f64().unwrap();
        let rust = shots::shifted_diff(&a, &b);
        // the same side of the duplicate limit is what matters
        assert_eq!(rust < shots::SHIFT_LIMIT, py < shots::SHIFT_LIMIT as f64, "{p}: rust {rust}");
    }
    eprintln!("{checked} frames; worst relative difference {:.3} ({})", worst.0, worst.1);
}
