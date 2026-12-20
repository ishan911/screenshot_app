//! A shot caught in the middle of a pixellate transition: the picture is a mosaic of
//! square blocks (Ren'Py's `pixellate` goes through 16..64 px blocks at 1280x720; seen
//! in 29 of 269 shots of 30 galleries, Dec 2026). The shot passes every other check
//! (lit, a woman, varied), so it has to be caught by its look.
//!
//! The look: nearly all the picture's edges lie on one regular grid, across and down,
//! with square cells. Art has edges anywhere; a layout of evenly spaced boxes (a chat
//! screen) has a grid down but not the same one across.

use image::DynamicImage;

/// Smallest and largest block, in px of a 1280-wide picture.
const MIN_P: f32 = 6.0;
const MAX_P: f32 = 80.0;
/// How much more edge lies on the grid than chance would put there.
const MIN_LIFT: f32 = 3.0;
/// Share of the grid's lines (inside the drawn part) that carry an edge.
const MIN_LIT: f32 = 0.5;
/// Grid lines needed on each axis (one inset picture's edge is not a grid).
const MIN_LINES: usize = 3;

/// One axis: the block size, how far above chance its grid holds the edges, the share
/// of its lines that carry an edge, and how many lines it has.
struct Grid {
    period: f32,
    lift: f32,
    lit: f32,
    lines: usize,
}

/// Grey, at most 1280 wide, the middle 3/4 each way (the game's frame and bars left out).
fn middle(img: &DynamicImage) -> image::GrayImage {
    let img = if img.width() > 1280 { img.resize(1280, 1280, image::imageops::FilterType::Triangle) } else { img.clone() };
    let g = img.to_luma8();
    let (w, h) = g.dimensions();
    image::imageops::crop_imm(&g, w / 8, h / 8, w - w / 4, h - h / 4).to_image()
}

/// Edge energy per column (`across`) or per row.
fn profile(g: &image::GrayImage, across: bool) -> Vec<f32> {
    let (w, h) = g.dimensions();
    let px = |x: u32, y: u32| g.get_pixel(x, y).0[0] as f32;
    if across {
        (0..w.saturating_sub(1)).map(|x| (0..h).map(|y| (px(x + 1, y) - px(x, y)).abs()).sum()).collect()
    } else {
        (0..h.saturating_sub(1)).map(|y| (0..w).map(|x| (px(x, y + 1) - px(x, y)).abs()).sum()).collect()
    }
}

/// The columns (or rows) within a px of each line of the grid `period`, `phase`.
fn near_lines(n: usize, period: f32, phase: f32) -> impl Iterator<Item = usize> {
    let count = ((n as f32 - phase) / period).ceil().max(0.0) as usize;
    (0..count).flat_map(move |k| {
        let c = phase + k as f32 * period;
        let lo = (c - 1.0).ceil().max(0.0) as usize;
        let hi = ((c + 1.0).floor() as usize).min(n - 1);
        lo..=hi
    })
}

fn grid(p: &[f32]) -> Option<Grid> {
    let n = p.len();
    let total: f32 = p.iter().sum();
    if n < 3 * MAX_P as usize || total <= 0.0 {
        return None;
    }
    // each period's best phase: the share of the edge energy on its lines
    let mut per: Vec<(f32, f32, f32)> = Vec::new();
    let mut period = MIN_P;
    while period < MAX_P {
        let mut best = (0.0f32, 0.0f32);
        let mut phase = 0.0;
        while phase < period {
            let s: f32 = near_lines(n, period, phase).map(|i| p[i]).sum::<f32>() / total;
            if s > best.0 {
                best = (s, phase);
            }
            phase += 0.5;
        }
        per.push((best.0, period, best.1));
        period += 0.25;
    }
    // chance puts ~3/period of the energy within a px of the lines; a multiple of the
    // block size lifts as much (every other line), so of the periods near the best lift,
    // the block itself is the one with the largest share
    let top = per.iter().map(|(s, p, _)| s * p).fold(0.0, f32::max);
    let &(share, period, phase) = per.iter().filter(|(s, p, _)| s * p >= 0.8 * top).max_by(|a, b| a.0.total_cmp(&b.0))?;
    // the lines inside the drawn part, and how many carry an edge
    let peak = p.iter().copied().fold(0.0, f32::max);
    let first = p.iter().position(|&v| v > 0.1 * peak)?;
    let last = p.iter().rposition(|&v| v > 0.1 * peak)?;
    let mut span: Vec<f32> = p[first..=last].to_vec();
    span.sort_by(f32::total_cmp);
    let thr = 2.0 * span[span.len() / 2];
    let count = ((n as f32 - phase) / period).ceil() as usize;
    let lines: Vec<usize> = (0..count).map(|k| (phase + k as f32 * period).round() as usize).filter(|&l| l < n - 1 && (first..=last).contains(&l)).collect();
    let on = lines.iter().filter(|&&l| p[l.saturating_sub(1)..=(l + 1).min(n - 1)].iter().any(|&v| v > thr)).count();
    Some(Grid { period, lift: share * period / 3.0, lit: on as f32 / lines.len().max(1) as f32, lines: lines.len() })
}

/// A mosaic: the shot was taken mid-pixellate.
pub fn pixelated(img: &DynamicImage) -> bool {
    let g = middle(img);
    let (Some(x), Some(y)) = (grid(&profile(&g, true)), grid(&profile(&g, false))) else { return false };
    let ok = |a: &Grid| a.lift >= MIN_LIFT && a.lit >= MIN_LIT && a.lines >= MIN_LINES;
    // square cells: the same block across and down (or a multiple: one axis may settle
    // on every other line)
    let r = x.period.max(y.period) / x.period.min(y.period);
    let square = [1.0f32, 2.0, 3.0, 4.0].iter().any(|k| (r - k).abs() <= 0.1 * k);
    ok(&x) && ok(&y) && square
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{imageops, Rgb, RgbImage};

    /// Smooth art with edges anywhere: gradients and a few shapes at odd places.
    fn art(seed: u32) -> RgbImage {
        RgbImage::from_fn(1280, 720, |x, y| {
            let (fx, fy) = (x as f32, y as f32);
            let v = 128.0 + 60.0 * ((fx * 0.013 + seed as f32).sin() + (fy * 0.021 + fx * 0.004).cos());
            let blob = ((fx - 400.0 - seed as f32 * 37.0).powi(2) + (fy - 300.0).powi(2)).sqrt() < 170.0 + (fx * 0.05).sin() * 20.0;
            let stripe = (fx * 0.7 + fy * 0.3).sin() > 0.95;
            let v = if blob { 255.0 - v } else if stripe { v * 0.5 } else { v };
            Rgb([v as u8, (v * 0.8) as u8, (255.0 - v) as u8])
        })
    }

    /// The art as a pixellate step shows it: averaged over `block` px squares.
    fn mosaic(img: &RgbImage, block: u32) -> RgbImage {
        let small = imageops::resize(img, 1280 / block, 720 / block, imageops::FilterType::Triangle);
        imageops::resize(&small, 1280, 720, imageops::FilterType::Nearest)
    }

    #[test]
    fn a_mosaic_is_told_from_the_art() {
        for seed in 0..3 {
            let a = art(seed);
            assert!(!pixelated(&DynamicImage::ImageRgb8(a.clone())), "art {seed}");
            for block in [16, 32, 43, 64] {
                assert!(pixelated(&DynamicImage::ImageRgb8(mosaic(&a, block))), "art {seed}, {block} px blocks");
            }
        }
    }

    #[test]
    fn evenly_spaced_boxes_are_not_a_mosaic() {
        // a chat screen: boxes every 80 px down, one column of them across
        let img = RgbImage::from_fn(1280, 720, |x, y| {
            let in_box = (300..1000).contains(&x) && y % 80 >= 10 && y % 80 < 70;
            if in_box { Rgb([220, 90, 90]) } else { Rgb([20, 20, 20]) }
        });
        assert!(!pixelated(&DynamicImage::ImageRgb8(img)));
    }

    #[test]
    fn a_plain_or_small_picture_is_not_a_mosaic() {
        assert!(!pixelated(&DynamicImage::new_rgb8(1280, 720)));
        assert!(!pixelated(&DynamicImage::new_rgb8(64, 36)));
    }
}
