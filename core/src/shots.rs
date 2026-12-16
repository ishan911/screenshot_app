//! Judging captured frames: pghub_scrapper screens.py's `frame_stats`,
//! `reject_reason`, `score`, `fingerprint` / `too_similar`, `shift_thumb` /
//! `shifted_diff` and `local_change`, ported. Thresholds are the ones measured
//! there; change them in both places.
//!
//! Resizing uses Catmull-Rom (bicubic, a = -0.5) with its support widened on
//! downscale, which is what Pillow's default `resize` does, so the numbers match
//! Python's rather than the browser extension's canvas (see tests/parity.rs).

use image::imageops::{self, FilterType};
use image::{DynamicImage, GrayImage, RgbImage};
use serde::{Deserialize, Serialize};

const FILTER: FilterType = FilterType::CatmullRom;

pub const SHIFT_W: u32 = 64;
pub const SHIFT_H: u32 = 36;
pub const SHIFT_ROWS: usize = (SHIFT_H as f32 * 0.68) as usize;
pub const SHIFT_LIMIT: f32 = 10.0;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct Stats {
    pub brightness: f32,
    pub contrast: f32,
    pub colour: f32,
    pub detail: f32,
    pub flat: f32,
}

/// Everything judging needs about one frame, computed once.
#[derive(Debug, Clone)]
pub struct Frame {
    pub stats: Stats,
    pub reason: Option<&'static str>,
    pub score: f32,
    /// 16x16 RGB: whole-frame duplicates.
    pub fp: Vec<f32>,
    /// 64x36 grey, top 68%: scrolled or panned duplicates.
    pub shift: Vec<f32>,
}

impl Frame {
    pub fn of(img: &DynamicImage) -> Frame {
        let stats = frame_stats(img);
        Frame {
            stats,
            reason: reject_reason(&stats),
            score: score(&stats),
            fp: thumb(img, 16, 16),
            shift: shift_thumb(img),
        }
    }
}

/// Pillow's "L": ITU-R 601-2 luma, rounded the way it does (integer maths).
fn luma(img: &DynamicImage) -> GrayImage {
    let rgb = img.to_rgb8();
    let (w, h) = rgb.dimensions();
    let mut out = GrayImage::new(w, h);
    for (x, y, p) in rgb.enumerate_pixels() {
        let [r, g, b] = p.0;
        let l = (r as u32 * 19595 + g as u32 * 38470 + b as u32 * 7471 + 0x8000) >> 16;
        out.put_pixel(x, y, image::Luma([l as u8]));
    }
    out
}

fn rgb_resized(img: &DynamicImage, w: u32, h: u32) -> RgbImage {
    imageops::resize(&img.to_rgb8(), w, h, FILTER)
}

fn mean(a: &[f32]) -> f32 {
    a.iter().sum::<f32>() / a.len() as f32
}

fn std(a: &[f32]) -> f32 {
    let m = mean(a);
    (a.iter().map(|v| (v - m) * (v - m)).sum::<f32>() / a.len() as f32).sqrt()
}

/// screens.py `frame_stats`: brightness, contrast, colourfulness, edge detail, flat share.
pub fn frame_stats(img: &DynamicImage) -> Stats {
    let small = rgb_resized(img, 64, 64);
    let n = (64 * 64) as usize;
    let (mut gray, mut rg, mut yb) = (Vec::with_capacity(n), Vec::with_capacity(n), Vec::with_capacity(n));
    let mut counts = [0u32; 512];
    for p in small.pixels() {
        let [r, g, b] = p.0.map(|c| c as f32);
        gray.push((r + g + b) / 3.0);
        rg.push(r - g);
        yb.push(0.5 * (r + g) - b);
        let [ri, gi, bi] = p.0.map(|c| (c / 32) as usize);
        counts[ri * 64 + gi * 8 + bi] += 1;
    }
    // Hasler and Suesstrunk colourfulness.
    let colour = (std(&rg).powi(2) + std(&yb).powi(2)).sqrt() + 0.3 * (mean(&rg).powi(2) + mean(&yb).powi(2)).sqrt();

    // Pillow's FIND_EDGES (8 at the centre, -1 around, clipped to 0..255) on 320x180
    // grey; it leaves the 1-pixel border as the source grey, and that counts in the mean.
    let (w, h) = (320usize, 180usize);
    let l = imageops::resize(&luma(img), w as u32, h as u32, FILTER);
    let px = |x: usize, y: usize| l.get_pixel(x as u32, y as u32).0[0] as i32;
    let mut edges: u64 = 0;
    for x in 0..w {
        edges += (px(x, 0) + px(x, h - 1)) as u64;
    }
    for y in 1..h - 1 {
        edges += (px(0, y) + px(w - 1, y)) as u64;
    }
    for y in 1..h - 1 {
        for x in 1..w - 1 {
            let v = 8 * px(x, y)
                - px(x - 1, y - 1) - px(x, y - 1) - px(x + 1, y - 1)
                - px(x - 1, y) - px(x + 1, y)
                - px(x - 1, y + 1) - px(x, y + 1) - px(x + 1, y + 1);
            edges += v.clamp(0, 255) as u64;
        }
    }

    Stats {
        brightness: mean(&gray),
        contrast: std(&gray),
        colour,
        detail: edges as f32 / (w * h) as f32,
        flat: *counts.iter().max().unwrap() as f32 / n as f32,
    }
}

/// screens.py `reject_reason`: why a frame is not worth a gallery place, or None.
pub fn reject_reason(st: &Stats) -> Option<&'static str> {
    if st.brightness < 14.0 && st.contrast < 10.0 {
        return Some("black");
    }
    if st.brightness > 242.0 && st.contrast < 10.0 {
        return Some("white");
    }
    if st.contrast < 9.0 {
        return Some("blank");
    }
    if st.flat > 0.80 && st.detail < 4.0 {
        return Some("loading-or-empty");
    }
    if st.detail < 2.2 {
        return Some("too-plain");
    }
    None
}

/// screens.py `score`: higher is a more interesting, more art-like frame.
pub fn score(st: &Stats) -> f32 {
    let s = st.colour.min(90.0) * 0.6 + st.detail.min(30.0) * 1.4 + st.contrast.min(70.0) * 0.5 - st.flat * 30.0;
    (s * 10.0).round() / 10.0
}

/// RGB at w x h as floats: the fingerprint (16x16) and the change detector's thumb (32x18).
pub fn thumb(img: &DynamicImage, w: u32, h: u32) -> Vec<f32> {
    rgb_resized(img, w, h).into_raw().into_iter().map(|c| c as f32).collect()
}

/// Grey at w x h: the session's sharp (160x90) and medium (192x108) change checks.
pub fn grey(img: &DynamicImage, w: u32, h: u32) -> Vec<f32> {
    imageops::resize(&luma(img), w, h, FILTER).into_raw().into_iter().map(|c| c as f32).collect()
}

pub fn mean_diff(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return f32::MAX;
    }
    a.iter().zip(b).map(|(x, y)| (x - y).abs()).sum::<f32>() / a.len() as f32
}

/// HTML games keep the same frame around every page, so two pages differ less in a
/// 16x16 thumbnail than two Ren'Py scenes do (screens.py DUP_LIMIT).
pub fn dup_limit(engine: &str) -> f32 {
    if engine == "html" { 7.0 } else { 16.0 }
}

pub fn too_similar(a: &[f32], b: &[f32], limit: f32) -> bool {
    mean_diff(a, b) < limit
}

/// screens.py `local_change` on 32x18 RGB thumbs: a few cells that changed a lot
/// (a new line of text), which the whole-screen mean hides.
pub fn local_change(a: &[f32], b: &[f32]) -> bool {
    if a.len() != b.len() {
        return true;
    }
    a.chunks_exact(3)
        .zip(b.chunks_exact(3))
        .filter(|(p, q)| ((p[0] - q[0]).abs() + (p[1] - q[1]).abs() + (p[2] - q[2]).abs()) / 3.0 > 12.0)
        .count()
        >= 3
}

/// Grey 64x36, top 68% only: the dialogue box at the bottom left out.
pub fn shift_thumb(img: &DynamicImage) -> Vec<f32> {
    let g = imageops::resize(&luma(img), SHIFT_W, SHIFT_H, FILTER);
    g.into_raw().into_iter().take(SHIFT_W as usize * SHIFT_ROWS).map(|c| c as f32).collect()
}

/// The smallest mean difference over shifts up to 35% up/down and 25% sideways
/// where at least half overlaps: a scrolled map or panned scene is a duplicate.
/// Measured: the same street scrolled 2.8, different scenes 26.6 and up.
pub fn shifted_diff(a: &[f32], b: &[f32]) -> f32 {
    let (h, w) = (SHIFT_ROWS as i32, SHIFT_W as i32);
    if a.len() != b.len() || a.len() != (h * w) as usize {
        return f32::MAX;
    }
    let my = (SHIFT_H as f32 * 0.35) as i32;
    let mx = (SHIFT_W as f32 * 0.25) as i32;
    let mut best = f32::MAX;
    for dy in -my..=my {
        for dx in -mx..=mx {
            let (hh, ww) = (h - dy.abs(), w - dx.abs());
            if ((hh * ww) as f32) < 0.5 * (h * w) as f32 {
                continue;
            }
            let (ya, yb, xa, xb) = (dy.max(0), (-dy).max(0), dx.max(0), (-dx).max(0));
            let mut s = 0.0f32;
            for y in 0..hh {
                let ra = ((ya + y) * w + xa) as usize;
                let rb = ((yb + y) * w + xb) as usize;
                for x in 0..ww as usize {
                    s += (a[ra + x] - b[rb + x]).abs();
                }
            }
            best = best.min(s / (hh * ww) as f32);
            if best < SHIFT_LIMIT {
                return best;
            }
        }
    }
    best
}

/// App only (no screens.py counterpart): how blocky a frame is, 0..1. A Ren'Py web
/// build draws a low-res stand-in, scaled up in blocks, until an image has downloaded;
/// its edges then sit on a few block-boundary columns and rows. The share of the
/// horizontal (vertical) change in the busiest 10% of columns (rows), the smaller of
/// the two. Measured: stand-ins 0.74-0.86 (run 3383, 9 frames); real frames at most
/// 0.38 there and 0.50 over the 201 labelled eval shots.
pub fn blockiness(img: &DynamicImage) -> f32 {
    let g = luma(img);
    let (w, h) = g.dimensions();
    if w < 20 || h < 20 {
        return 0.0;
    }
    let (w, h) = (w as usize, h as usize);
    let px = g.as_raw();
    let mut cols = vec![0u64; w - 1];
    let mut rows = vec![0u64; h - 1];
    for y in 0..h {
        let r = &px[y * w..(y + 1) * w];
        for x in 0..w - 1 {
            cols[x] += r[x].abs_diff(r[x + 1]) as u64;
        }
        if y + 1 < h {
            let n = &px[(y + 1) * w..(y + 2) * w];
            rows[y] = r.iter().zip(n).map(|(a, b)| a.abs_diff(*b) as u64).sum();
        }
    }
    let conc = |mut v: Vec<u64>| {
        let total: u64 = v.iter().sum();
        if total == 0 {
            return 0.0;
        }
        v.sort_unstable_by(|a, b| b.cmp(a));
        let k = (v.len() / 10).max(1);
        v[..k].iter().sum::<u64>() as f32 / total as f32
    };
    conc(cols).min(conc(rows))
}

/// Blocky enough to be a stand-in, not the picture (see blockiness).
pub const BLOCKY: f32 = 0.65;

/// A new frame against the ones already kept: its reject reason, "duplicate", or
/// None when it earns a place. The shifted test only where whole-frame duplicates
/// use the loose limit (not HTML: its pages share a layout).
pub fn judge<'a>(shot: &Frame, kept: impl IntoIterator<Item = &'a Frame>, engine: &str) -> Option<&'static str> {
    if let Some(r) = shot.reason {
        return Some(r);
    }
    let limit = dup_limit(engine);
    for k in kept {
        if too_similar(&shot.fp, &k.fp, limit) {
            return Some("duplicate");
        }
        if limit >= 16.0 && shifted_diff(&shot.shift, &k.shift) < SHIFT_LIMIT {
            return Some("duplicate");
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, RgbImage};

    fn solid(r: u8, g: u8, b: u8) -> DynamicImage {
        DynamicImage::ImageRgb8(RgbImage::from_pixel(1280, 720, Rgb([r, g, b])))
    }

    fn noise(seed: u32) -> DynamicImage {
        let mut s = seed;
        DynamicImage::ImageRgb8(RgbImage::from_fn(1280, 720, |x, y| {
            s = s.wrapping_mul(1664525).wrapping_add(1013904223);
            let v = (s >> 24) as u8;
            Rgb([v, ((x / 40) * 7) as u8, ((y / 40) * 11) as u8])
        }))
    }

    #[test]
    fn rejects_black_white_and_blank() {
        assert_eq!(Frame::of(&solid(0, 0, 0)).reason, Some("black"));
        assert_eq!(Frame::of(&solid(255, 255, 255)).reason, Some("white"));
        assert_eq!(Frame::of(&solid(120, 60, 30)).reason, Some("blank"));
    }

    #[test]
    fn keeps_a_busy_frame_and_drops_its_duplicate() {
        let a = Frame::of(&noise(1));
        assert_eq!(a.reason, None, "{:?}", a.stats);
        assert_eq!(judge(&Frame::of(&noise(1)), [&a], "renpy"), Some("duplicate"));
    }

    #[test]
    fn shifted_copy_is_a_duplicate() {
        let base = noise(7).to_rgb8();
        let moved = DynamicImage::ImageRgb8(RgbImage::from_fn(1280, 720, |x, y| *base.get_pixel(x, (y + 60).min(719))));
        let a = shift_thumb(&DynamicImage::ImageRgb8(base.clone()));
        let b = shift_thumb(&moved);
        assert!(shifted_diff(&a, &b) < SHIFT_LIMIT);
    }

    #[test]
    fn a_blocky_stand_in_is_told_from_a_busy_frame() {
        // the picture at 1/40 scale, blown up in blocks: what a Ren'Py web stand-in is
        let small = noise(3).resize_exact(32, 18, FilterType::Triangle);
        let blocky = small.resize_exact(1280, 720, FilterType::Nearest);
        assert!(blockiness(&blocky) > BLOCKY, "{}", blockiness(&blocky));
        assert!(blockiness(&noise(3)) < 0.3, "{}", blockiness(&noise(3)));
    }

    #[test]
    fn local_change_needs_three_cells() {
        let a = vec![0.0f32; 32 * 18 * 3];
        let mut b = a.clone();
        for i in 0..2 {
            b[i * 3] = 100.0;
            b[i * 3 + 1] = 100.0;
            b[i * 3 + 2] = 100.0;
        }
        assert!(!local_change(&a, &b));
        b[30] = 100.0;
        b[31] = 100.0;
        b[32] = 100.0;
        assert!(local_change(&a, &b));
    }
}
