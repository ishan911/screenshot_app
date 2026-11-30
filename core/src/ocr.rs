//! OCR on frames that would be kept (screens.py text_cover / text_heavy /
//! error_on_frame): pages that are mostly text, and error messages over game art.
//! Tesseract through its command line: the app ships it on Windows (a sidecar), and
//! on macOS uses Homebrew's when there. Without it, these checks pass every frame
//! and the namer (Claude) is the one that drops such frames.

use image::{imageops, DynamicImage};
use once_cell::sync::Lazy;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

static TESSERACT: Lazy<Option<PathBuf>> = Lazy::new(|| {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(p) = std::env::var("SCREENS_TESSERACT") {
        candidates.push(p.into());
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join(if cfg!(windows) { "tesseract.exe" } else { "tesseract" }));
        }
    }
    candidates.extend(["/opt/homebrew/bin/tesseract", "/usr/local/bin/tesseract", "/usr/bin/tesseract"].map(PathBuf::from));
    candidates.push(PathBuf::from("tesseract"));
    candidates.into_iter().find(|p| Command::new(p).arg("--version").stdout(Stdio::null()).stderr(Stdio::null()).status().map(|s| s.success()).unwrap_or(false))
});

pub fn available() -> bool {
    TESSERACT.is_some()
}

fn png_of(img: &DynamicImage) -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    let _ = img.write_to(&mut out, image::ImageFormat::Png);
    out.into_inner()
}

fn run(img: &DynamicImage, tsv: bool) -> Option<String> {
    let exe = TESSERACT.as_ref()?;
    let mut cmd = Command::new(exe);
    cmd.args(["stdin", "stdout", "--psm", "11"]);
    if tsv {
        cmd.arg("tsv");
    }
    let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    child.stdin.take()?.write_all(&png_of(img)).ok()?;
    let out = child.wait_with_output().ok()?;
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Grey, 960 wide, and its inverse: light and dark text both.
fn passes(img: &DynamicImage) -> [DynamicImage; 2] {
    let h = ((img.height() as f64) * 960.0 / img.width() as f64).round().max(1.0) as u32;
    let g = DynamicImage::ImageLuma8(imageops::resize(&img.to_luma8(), 960, h, imageops::FilterType::Triangle));
    let mut inv = g.clone();
    inv.invert();
    [g, inv]
}

/// (share of the frame covered by words Tesseract is sure of, vertical spread of them).
pub fn text_cover(img: &DynamicImage) -> (f32, f32) {
    let mut best = (0.0f32, 0.0f32);
    for g in passes(img) {
        let Some(tsv) = run(&g, true) else { return best };
        let (mut area, mut top, mut bottom) = (0f32, f32::MAX, 0f32);
        for line in tsv.lines().skip(1) {
            let c: Vec<&str> = line.split('\t').collect();
            if c.len() < 12 {
                continue;
            }
            let conf: f32 = c[10].parse().unwrap_or(-1.0);
            let letters = c[11].chars().filter(|ch| ch.is_ascii_alphabetic()).count();
            if conf > 60.0 && letters > 1 {
                let (t, w, h): (f32, f32, f32) = (c[7].parse().unwrap_or(0.0), c[8].parse().unwrap_or(0.0), c[9].parse().unwrap_or(0.0));
                area += w * h;
                top = top.min(t);
                bottom = bottom.max(t + h);
            }
        }
        let cover = area / (g.width() * g.height()) as f32;
        if cover > best.0 {
            best = (cover, (bottom - top) / g.height() as f32);
        }
    }
    best
}

/// Mostly text: a disclaimer, notice or menu page (scenes measured up to ~2%; a
/// disclaimer 19% over half the height).
pub fn text_heavy(img: &DynamicImage) -> bool {
    let (cover, spread) = text_cover(img);
    cover >= 0.08 && spread >= 0.4
}

static ERROR_TEXT: Lazy<regex::Regex> = Lazy::new(|| {
    regex::Regex::new(r"(?i)failed to load|loading error|now loading|an exception has occurred|traceback|is not defined|cannot read propert|uncaught|is not a function|\berror\s*:|script error").unwrap()
});

/// The error text OCR reads on the frame, or None.
pub fn error_on_frame(img: &DynamicImage) -> Option<String> {
    for g in passes(img) {
        let text = run(&g, false)?;
        let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if let Some(m) = ERROR_TEXT.find(&flat) {
            return Some(m.as_str().to_string());
        }
    }
    None
}

/// Why OCR drops this frame from the gallery, or None.
pub fn reject(jpeg: &[u8]) -> Option<String> {
    if !available() {
        return None;
    }
    let img = image::load_from_memory(jpeg).ok()?;
    if text_heavy(&img) {
        return Some("text-heavy".into());
    }
    error_on_frame(&img).map(|e| format!("error on screen ({e})"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn plain_frame_is_not_text() {
        if !super::available() {
            return;
        }
        let img = image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(1280, 720, image::Rgb([40, 90, 140])));
        assert!(!super::text_heavy(&img));
        assert_eq!(super::error_on_frame(&img), None);
    }
}
