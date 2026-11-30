//! ONNX Runtime's CoreML provider (vision.rs) calls `__isPlatformVersionAtLeast` (Objective-C
//! `@available`), which lives in clang's runtime library; Rust links with -nodefaultlibs, so
//! it is added here (a link-lib, so the app binary that uses this crate gets it too).
fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        let out = std::process::Command::new("xcrun").args(["clang", "--print-resource-dir"]).output();
        if let Ok(o) = out {
            let dir = String::from_utf8_lossy(&o.stdout).trim().to_string();
            println!("cargo:rustc-link-search=native={dir}/lib/darwin");
            println!("cargo:rustc-link-lib=static=clang_rt.osx");
        }
    }
    println!("cargo:rerun-if-changed=build.rs");
}
