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

/// A main menu's way into the story, in order of preference ("New Game" is two words).
const START_LABELS: [&[&str]; 4] = [&["start"], &["new", "game"], &["begin"], &["play"]];

/// Where Tesseract's TSV (of an image w x h) reads a Start label: the label's middle,
/// as fractions of the image.
fn start_in_tsv(tsv: &str, w: f32, h: f32) -> Option<(f32, f32)> {
    // (line key, word lowercased, left, top, width, height) of the words it is sure of
    let words: Vec<(String, String, f32, f32, f32, f32)> = tsv
        .lines()
        .skip(1)
        .filter_map(|line| {
            let c: Vec<&str> = line.split('\t').collect();
            if c.len() < 12 || c[10].parse::<f32>().unwrap_or(-1.0) < 50.0 {
                return None;
            }
            let word: String = c[11].chars().filter(|ch| ch.is_alphanumeric()).collect::<String>().to_lowercase();
            if word.is_empty() {
                return None;
            }
            let n = |i: usize| c[i].parse::<f32>().unwrap_or(0.0);
            Some((format!("{}-{}-{}", c[2], c[3], c[4]), word, n(6), n(7), n(8), n(9)))
        })
        .collect();
    for label in START_LABELS {
        for i in 0..words.len() {
            let Some(run) = words.get(i..i + label.len()) else { continue };
            if run.iter().zip(label.iter()).all(|(wd, l)| wd.1 == *l) && run.iter().all(|wd| wd.0 == run[0].0) {
                let (l, t) = (run[0].2, run.iter().map(|wd| wd.3).fold(f32::MAX, f32::min));
                let last = run.last().unwrap();
                let (r, b) = (last.2 + last.4, run.iter().map(|wd| wd.3 + wd.5).fold(0.0, f32::max));
                return Some(((l + r) / 2.0 / w, (t + b) / 2.0 / h));
            }
        }
    }
    None
}

/// Where a main menu's Start (New Game, Begin, Play) is read on the frame, as
/// fractions of it; None without Tesseract or with no such label.
pub fn find_start(img: &DynamicImage) -> Option<(f32, f32)> {
    passes(img).into_iter().find_map(|g| start_in_tsv(&run(&g, true)?, g.width() as f32, g.height() as f32))
}

/// A line of text OCR read: its words, middle and height, as fractions of the image.
#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub text: String,
    pub x: f32,
    pub y: f32,
    pub h: f32,
}

/// The lines in Tesseract's TSV (of an image w x h), words it is sure of only.
fn lines_in_tsv(tsv: &str, w: f32, h: f32) -> Vec<Line> {
    // (key, text, left, top, right, bottom)
    let mut acc: Vec<(String, String, f32, f32, f32, f32)> = Vec::new();
    for row in tsv.lines().skip(1) {
        let c: Vec<&str> = row.split('\t').collect();
        if c.len() < 12 || c[10].parse::<f32>().unwrap_or(-1.0) < 50.0 || c[11].trim().is_empty() {
            continue;
        }
        let n = |i: usize| c[i].parse::<f32>().unwrap_or(0.0);
        let (l, t, r, b) = (n(6), n(7), n(6) + n(8), n(7) + n(9));
        let key = format!("{}-{}-{}", c[2], c[3], c[4]);
        match acc.iter_mut().find(|a| a.0 == key) {
            Some(a) => {
                a.1 = format!("{} {}", a.1, c[11].trim());
                (a.2, a.3, a.4, a.5) = (a.2.min(l), a.3.min(t), a.4.max(r), a.5.max(b));
            }
            None => acc.push((key, c[11].trim().to_string(), l, t, r, b)),
        }
    }
    acc.into_iter().map(|(_, text, l, t, r, b)| Line { text, x: (l + r) / 2.0 / w, y: (t + b) / 2.0 / h, h: (b - t) / h }).collect()
}

/// Words of Ren'Py's own screens (save / load / preferences), never of a story choice.
const SYSTEM_WORDS: [&str; 7] = ["slot", "empty", "page", "save", "load", "preferences", "quick"];

/// A Ren'Py choice menu read on the frame: two to six short lines stacked in the
/// middle, each centred (the question over them, "Skip Intro?", left out).
fn choices_in_lines(lines: &[Line]) -> Vec<Line> {
    let mut c: Vec<Line> = lines
        .iter()
        .filter(|l| {
            let words = l.text.split_whitespace().count();
            let letters = l.text.chars().filter(|ch| ch.is_alphabetic()).count();
            (l.x - 0.5).abs() < 0.08 && l.y > CHOICE_BAND.0 && l.y < CHOICE_BAND.1 && words <= 8 && letters >= 2 && !l.text.trim_end().ends_with('?')
        })
        .cloned()
        .collect();
    c.sort_by(|a, b| a.y.partial_cmp(&b.y).unwrap_or(std::cmp::Ordering::Equal));
    // stacked: neighbours no further apart than a few line heights, on one centre line
    let close = c.windows(2).all(|p| p[1].y - p[0].y < 6.0 * p[0].h.max(0.02));
    let (lo, hi) = c.iter().fold((f32::MAX, f32::MIN), |(lo, hi), l| (lo.min(l.x), hi.max(l.x)));
    // Ren'Py's own screens (a load page's "Empty Slot." column) are no story choice
    let system = c.iter().any(|l| l.text.to_lowercase().split(|ch: char| !ch.is_alphanumeric()).any(|w| SYSTEM_WORDS.contains(&w)));
    if (2..=6).contains(&c.len()) && close && hi - lo < 0.04 && !system {
        c
    } else {
        Vec::new()
    }
}

/// The band of the frame a choice menu is looked for in (fractions of its height).
const CHOICE_BAND: (f32, f32) = (0.15, 0.9);

/// The choices of a menu read on the frame, top to bottom (empty: none, or no Tesseract).
/// Only the middle band is read: a big title over the menu made Tesseract miss the
/// small choices under it altogether ("Skip Intro?" over Yes / No, 96% sure of each
/// once the title was cut off).
pub fn find_choices(img: &DynamicImage) -> Vec<Line> {
    let (top, bottom) = CHOICE_BAND;
    let (y0, bh) = ((img.height() as f32 * top) as u32, (img.height() as f32 * (bottom - top)) as u32);
    let band = img.crop_imm(0, y0, img.width(), bh.max(1));
    passes(&band)
        .into_iter()
        .filter_map(|g| {
            let lines = lines_in_tsv(&run(&g, true)?, g.width() as f32, g.height() as f32)
                .into_iter()
                .map(|l| Line { y: top + l.y * (bottom - top), h: l.h * (bottom - top), ..l })
                .collect::<Vec<_>>();
            Some(choices_in_lines(&lines))
        })
        .max_by_key(|c| c.len())
        .unwrap_or_default()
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

    fn tsv(rows: &[(&str, i32, i32, &str)]) -> String {
        // level page block par line word left top width height conf text
        let mut out = String::from("level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext\n");
        for (i, (line, left, top, text)) in rows.iter().enumerate() {
            out += &format!("5\t1\t1\t1\t{line}\t{i}\t{left}\t{top}\t40\t20\t90\t{text}\n");
        }
        out
    }

    #[test]
    fn start_is_found_before_other_labels() {
        let t = tsv(&[("1", 100, 100, "Load"), ("2", 100, 200, "Start."), ("3", 100, 300, "Play")]);
        let (x, y) = super::start_in_tsv(&t, 1000.0, 1000.0).unwrap();
        assert!((x - 0.12).abs() < 1e-3 && (y - 0.21).abs() < 1e-3);
    }

    #[test]
    fn new_game_must_be_on_one_line() {
        let split = tsv(&[("1", 100, 100, "New"), ("2", 100, 200, "Game")]);
        assert_eq!(super::start_in_tsv(&split, 1000.0, 1000.0), None);
        let one = tsv(&[("1", 100, 100, "NEW"), ("1", 150, 100, "GAME")]);
        let (x, _) = super::start_in_tsv(&one, 1000.0, 1000.0).unwrap();
        assert!((x - 0.145).abs() < 1e-3);
    }

    #[test]
    fn no_label_no_start() {
        assert_eq!(super::start_in_tsv(&tsv(&[("1", 0, 0, "Preferences"), ("2", 0, 50, "Quit")]), 100.0, 100.0), None);
    }

    #[test]
    fn a_centred_menu_is_read_without_its_question() {
        // 1000 x 1000: the question, Yes and No under it, and a quick menu at the bottom
        let t = tsv(&[("1", 440, 100, "Skip"), ("1", 500, 100, "Intro?"), ("2", 480, 500, "Yes"), ("3", 480, 550, "No"), ("4", 700, 960, "Save")]);
        let c = super::choices_in_lines(&super::lines_in_tsv(&t, 1000.0, 1000.0));
        assert_eq!(c.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(), ["Yes", "No"]);
        assert!((c[1].y - 0.56).abs() < 1e-3);
    }

    #[test]
    fn dialogue_at_the_side_is_no_menu() {
        let t = tsv(&[("1", 100, 700, "Hello"), ("2", 100, 750, "there")]);
        assert!(super::choices_in_lines(&super::lines_in_tsv(&t, 1000.0, 1000.0)).is_empty());
    }

    #[test]
    fn a_load_page_is_no_menu() {
        let t = tsv(&[("1", 480, 300, "9."), ("1", 520, 300, "Empty"), ("2", 480, 340, "10."), ("2", 520, 340, "Empty"), ("2", 580, 340, "Slot.")]);
        assert!(super::choices_in_lines(&super::lines_in_tsv(&t, 1000.0, 1000.0)).is_empty());
    }

    #[test]
    fn lines_off_one_centre_are_no_menu() {
        let t = tsv(&[("1", 430, 500, "Yes"), ("2", 530, 550, "No")]);
        assert!(super::choices_in_lines(&super::lines_in_tsv(&t, 1000.0, 1000.0)).is_empty());
    }
}
