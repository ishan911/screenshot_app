//! Times each vision model on CPU (threads) and CoreML (static shapes, MLProgram).
use screens_core as _;
use ndarray::Array4;
use ort::{session::Session, value::TensorRef};
use std::time::Instant;

fn time(env: &ort::environment::Environment, name: &str, path: &str, shape: [usize; 4], coreml: bool, threads: usize) {
    let mut b = Session::builder(env).unwrap();
    if coreml {
        b = b.with_execution_providers([ort::ep::CoreML::default()
            .with_model_format(ort::ep::coreml::ModelFormat::MLProgram)
            .with_static_input_shapes(true)
            .build()]).unwrap();
    }
    b = b.with_intra_threads(threads).unwrap();
    let mut s = match b.commit_from_file(path) { Ok(s) => s, Err(e) => { println!("{name} load failed: {e}"); return } };
    let x = Array4::<f32>::from_elem(shape, 0.5);
    let mut ok = true;
    let t = Instant::now();
    for _ in 0..5 {
        if let Err(e) = s.run(ort::inputs![TensorRef::from_array_view(&x).unwrap()]) { println!("{name} {} run failed: {e}", if coreml { "coreml" } else { "cpu" }); ok = false; break; }
    }
    if ok { println!("{name:<10} {:<7} threads {threads}: {:>5} ms", if coreml { "coreml" } else { "cpu" }, t.elapsed().as_millis() / 5); }
}

fn main() {
    let env = ort::init().with_name("speed").build().unwrap();
    let m = "bench/eval/models-rust";
    let _ = m;
    let models = [("wd-convnext", "bench/eval/models/wd-convnext/model.onnx", [1, 448, 448, 3]), ("wd-vit", "bench/eval/models/wd-vit/model.onnx", [1, 448, 448, 3])];
    for (n, f, sh) in models {
        let p = f.to_string();
        time(&env, n, &p, sh, false, 2);
        time(&env, n, &p, sh, false, 6);
        // CoreML crashes the process on these (MPS assertion)
    }
}
