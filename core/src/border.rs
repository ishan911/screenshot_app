//! The game's own frame around its art, cut off the shots before upload.
//!
//! Some games draw their pictures smaller than the screen: Altered Destiny (Ren'Py,
//! 1920x1080) shows its 1600x900 renders at the bottom centre, so a shot of the view
//! has a 107 px band each side and 120 px on top, black or the game's own frame (a
//! checkerboard, a dark bar). The app shoots the whole view, so the band reached the
//! gallery. Nothing about one shot tells a frame from dark art; across a run it shows:
//! the frame is the same pixels in every shot that has it, the art is not.
//!
//! So, for a shot: compare it with each other candidate of the run (160x90 grey). The
//! whole columns and rows at its edges that match the other one are that pair's border.
//! The border box that most pairs agree on (at least MIN_SUPPORT) is the coarse box; it
//! is refined to the pixel on the full shots of a few of those pairs. It is used only
//! when it keeps the view's shape (a game's inset picture does, a run of shots of one
//! room that share their edges almost never does) and most of the picture.

use crate::player::strip::Strip;
use crate::Log;
use image::{DynamicImage, GrayImage};

pub const SW: usize = 160;
pub const SH: usize = 90;
/// Grey levels two frames may differ by and still be "the same pixel" (JPEG noise).
const TOL: f32 = 8.0;
/// The same at full size (sharper, so noisier).
const TOL_FULL: i32 = 14;
/// Share of a column or row that must match for it to be border.
const LINE_SHARE: f32 = 0.95;
/// Other shots that must agree on a box.
pub const MIN_SUPPORT: usize = 3;
/// A box's width/height may differ from the view's by this share.
const ASPECT_TOL: f32 = 0.04;
/// At least this share of the view stays.
const MIN_AREA: f32 = 0.4;
/// The same for a plain black border found on one shot: its straight lit edges on every
/// cut side are proof enough (a Koikatsu game's 16:9 art at 62% in a black 16:9 canvas,
/// 39% of the view, was left whole in the gallery).
const MIN_BLACK_AREA: f32 = 0.2;
/// Pixels taken inside a refined edge (JPEG ringing along the art's border).
const INSET_PX: u32 = 2;
/// Bars of another shape than the view: opposite bars differ by at most this share of
/// the side, are at most this grey, in this share of their pixels.
const BARS_EVEN: f32 = 0.01;
const BAR_GREY: u8 = 24;
const BAR_SHARE: f32 = 0.98;

/// Trimmed cells per side: left, right, top, bottom.
pub type Trim = [usize; 4];

/// A frame as the border search compares it: 160x90 grey.
pub fn small_of(img: &DynamicImage) -> Vec<f32> {
    crate::shots::grey(img, SW as u32, SH as u32)
}

fn same(a: f32, b: f32) -> bool {
    (a - b).abs() <= TOL
}

/// The border two frames share: how many whole columns / rows at each edge match.
/// None when they match all over (the same shot) or share no border.
pub fn pair_trim(a: &[f32], b: &[f32]) -> Option<Trim> {
    if a.len() != SW * SH || b.len() != SW * SH {
        return None;
    }
    let col = |x: usize| (0..SH).filter(|&y| same(a[y * SW + x], b[y * SW + x])).count() as f32 >= LINE_SHARE * SH as f32;
    let row = |y: usize| (0..SW).filter(|&x| same(a[y * SW + x], b[y * SW + x])).count() as f32 >= LINE_SHARE * SW as f32;
    let left = (0..SW).take_while(|&x| col(x)).count();
    if left == SW {
        return None;
    }
    let right = (0..SW).rev().take_while(|&x| col(x)).count();
    let top = (0..SH).take_while(|&y| row(y)).count();
    let bottom = (0..SH).rev().take_while(|&y| row(y)).count();
    let t = [left, right, top, bottom];
    (t.iter().sum::<usize>() >= 3).then_some(t)
}

fn near(a: &Trim, b: &Trim) -> bool {
    a.iter().zip(b).all(|(x, y)| x.abs_diff(*y) <= 1)
}

/// The border box most of the other frames agree on, with the frames that agree.
pub struct Coarse {
    pub trim: Trim,
    pub support: Vec<usize>,
}

/// The coarse box of `target` among `others` (the run's other candidates).
pub fn coarse(target: &[f32], others: &[Vec<f32>]) -> Option<Coarse> {
    let pairs: Vec<(usize, Trim)> = others.iter().enumerate().filter_map(|(i, o)| pair_trim(target, o).map(|t| (i, t))).collect();
    // the box with the most pairs within a cell of it; ties: the larger picture
    let (best, n) = pairs
        .iter()
        .map(|(_, t)| (t, pairs.iter().filter(|(_, u)| near(t, u)).count()))
        .max_by(|(ta, na), (tb, nb)| na.cmp(nb).then(tb.iter().sum::<usize>().cmp(&ta.iter().sum::<usize>())))?;
    if n < MIN_SUPPORT {
        return None;
    }
    let group: Vec<&(usize, Trim)> = pairs.iter().filter(|(_, u)| near(best, u)).collect();
    // the smallest trim of the group on each side: a pair whose art is dark at an edge
    // matches the frame a cell further in
    let mut trim = *best;
    for (s, v) in trim.iter_mut().enumerate() {
        *v = group.iter().map(|(_, u)| u[s]).min().unwrap_or(*v);
    }
    Some(Coarse { trim, support: group.iter().map(|(i, _)| *i).collect() })
}

/// The coarse box to the pixel, on the full-size target and a few supporting frames
/// (same size): x, y, w, h. None when it is not a frame worth cutting.
pub fn refine(target: &GrayImage, supports: &[GrayImage], c: &Coarse) -> Option<[u32; 4]> {
    let (w, h) = target.dimensions();
    let supports: Vec<&GrayImage> = supports.iter().filter(|s| s.dimensions() == (w, h)).collect();
    if supports.is_empty() {
        return None;
    }
    let need = supports.len().div_ceil(2).max(1);
    let px = |img: &GrayImage, x: u32, y: u32| img.get_pixel(x, y).0[0] as i32;
    let col = |x: u32| {
        supports.iter().filter(|s| (0..h).filter(|&y| (px(target, x, y) - px(s, x, y)).abs() <= TOL_FULL).count() as f32 >= LINE_SHARE * h as f32).count() >= need
    };
    let row = |y: u32| {
        supports.iter().filter(|s| (0..w).filter(|&x| (px(target, x, y) - px(s, x, y)).abs() <= TOL_FULL).count() as f32 >= LINE_SHARE * w as f32).count() >= need
    };
    let (sx, sy) = (w as f32 / SW as f32, h as f32 / SH as f32);
    // from two cells outside the coarse edge, inward to the first line that is art
    let edge = |cells: usize, scale: f32, len: u32, line: &dyn Fn(u32) -> bool, flip: bool| -> u32 {
        if cells == 0 {
            return 0;
        }
        let from = ((cells as f32 - 2.0).max(0.0) * scale) as u32;
        let to = (((cells + 2) as f32 * scale) as u32).min(len / 2);
        let at = |i: u32| if flip { len - 1 - i } else { i };
        let n = (from..to).find(|&i| !line(at(i))).unwrap_or(to);
        if n == 0 { 0 } else { n + INSET_PX }
    };
    let left = edge(c.trim[0], sx, w, &col, false);
    let right = edge(c.trim[1], sx, w, &col, true);
    let top = edge(c.trim[2], sy, h, &row, false);
    let bottom = edge(c.trim[3], sy, h, &row, true);
    let (bw, bh) = (w.checked_sub(left + right)?, h.checked_sub(top + bottom)?);
    if bw == 0 || bh == 0 {
        return None;
    }
    // worth it: a band of at least 2% somewhere
    if (left.max(right) as f32) < 0.02 * w as f32 && (top.max(bottom) as f32) < 0.02 * h as f32 {
        return None;
    }
    if ((bw * bh) as f32) < MIN_AREA * (w * h) as f32 {
        return None;
    }
    let (view, boxed) = (w as f32 / h as f32, bw as f32 / bh as f32);
    if (boxed / view - 1.0).abs() > ASPECT_TOL && !bars(target, [left, right, top, bottom]) {
        return None;
    }
    Some([left, top, bw, bh])
}

/// Letterbox or pillarbox bars: the same height top and bottom (or width each side),
/// none the other way, plain dark. A picture of another shape than the view (a 2.4:1
/// video, 4:3 art) has them; a run of dark shots sharing a black background does not
/// share bars that even.
fn bars(img: &GrayImage, [left, right, top, bottom]: [u32; 4]) -> bool {
    let (w, h) = img.dimensions();
    let even = |a: u32, b: u32, len: u32| a > 0 && b > 0 && a.abs_diff(b) as f32 <= BARS_EVEN * len as f32;
    let none = |a: u32, b: u32| a <= INSET_PX + 1 && b <= INSET_PX + 1;
    let shape = (even(top, bottom, h) && none(left, right)) || (even(left, right, w) && none(top, bottom));
    if !shape {
        return false;
    }
    // inside the cut (the edge line is the art's, JPEG-blurred)
    let band = |x: u32, y: u32| x + INSET_PX < left || x >= w - right + INSET_PX || y + INSET_PX < top || y >= h - bottom + INSET_PX;
    let (mut n, mut dark) = (0u32, 0u32);
    for (x, y, p) in img.enumerate_pixels() {
        if band(x, y) {
            n += 1;
            dark += (p.0[0] <= BAR_GREY) as u32;
        }
    }
    n > 0 && dark as f32 >= BAR_SHARE * n as f32
}

/// Which of these pictures (an old gallery, same game) carry the game's frame: the same
/// search as `crop_picks`, the gallery's other shots standing in for the run's frames.
pub fn framed(imgs: &[DynamicImage]) -> Vec<bool> {
    if imgs.len() < MIN_SUPPORT + 1 {
        return vec![false; imgs.len()];
    }
    let smalls: Vec<Vec<f32>> = imgs.iter().map(small_of).collect();
    let greys: Vec<GrayImage> = imgs.iter().map(|i| i.to_luma8()).collect();
    (0..imgs.len())
        .map(|i| {
            let others: Vec<Vec<f32>> = smalls.iter().enumerate().filter(|(j, _)| *j != i).map(|(_, s)| s.clone()).collect();
            let idx: Vec<usize> = (0..imgs.len()).filter(|&j| j != i).collect();
            let Some(c) = coarse(&smalls[i], &others) else { return false };
            let supports: Vec<GrayImage> = c.support.iter().take(3).map(|&k| greys[idx[k]].clone()).collect();
            refine(&greys[i], &supports, &c).is_some()
        })
        .collect()
}

/// A JPEG cut to `r` (x, y, w, h), quality 90 like the shots.
pub fn crop_jpeg(img: &DynamicImage, r: [u32; 4]) -> Option<Vec<u8>> {
    let cut = img.crop_imm(r[0], r[1], r[2], r[3]);
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 90).encode_image(&cut.to_rgb8()).ok()?;
    Some(out)
}

/// The full-size picks of a run with the game's frame cut off, each against the run's
/// candidates (`strip`). A pick without a frame is left as it is.
pub fn crop_picks(strip: &Strip, picks: &mut [(Vec<u8>, Option<String>)], log: &Log) {
    if picks.is_empty() || strip.shots.len() < MIN_SUPPORT + 1 {
        return;
    }
    let others: Vec<Vec<f32>> = strip
        .shots
        .iter()
        .map(|k| image::load_from_memory(&k.preview).map(|i| small_of(&i)).unwrap_or_default())
        .collect();
    let mut cut = 0;
    // the picks cut, by the box: (box, the pick's grey before the cut)
    let mut boxes: Vec<([u32; 4], GrayImage)> = Vec::new();
    let mut left: Vec<usize> = Vec::new();
    for (n, (jpeg, _)) in picks.iter_mut().enumerate() {
        let Ok(img) = image::load_from_memory(jpeg) else { continue };
        let Some(c) = coarse(&small_of(&img), &others) else {
            left.push(n);
            continue;
        };
        // a few of the frames that agree, at full size (the earliest: on disk already)
        let supports: Vec<GrayImage> = c
            .support
            .iter()
            .take(3)
            .filter_map(|&i| strip.shots[i].full().ok())
            .filter_map(|j| image::load_from_memory(&j).ok())
            .map(|i| i.to_luma8())
            .collect();
        let grey = img.to_luma8();
        let Some(r) = refine(&grey, &supports, &c) else {
            left.push(n);
            continue;
        };
        if let Some(out) = crop_jpeg(&img, r) {
            log(format!("[border] pick {}: the game's frame cut off, {}x{} at {},{} of {}x{}", n + 1, r[2], r[3], r[0], r[1], img.width(), img.height()));
            *jpeg = out;
            cut += 1;
            boxes.push((r, grey));
        }
    }
    // a pick the search missed (too few of the run's frames agreed with it) whose band
    // is the same pixels as a cut pick's frame: the same frame, the same cut
    if let Some((r, frame)) = most_common(&boxes) {
        for n in left {
            let Ok(img) = image::load_from_memory(&picks[n].0) else { continue };
            if !same_frame(&img.to_luma8(), frame, r) {
                continue;
            }
            if let Some(out) = crop_jpeg(&img, r) {
                log(format!("[border] pick {}: the same frame as the others, cut the same", n + 1));
                picks[n].0 = out;
                cut += 1;
            }
        }
    }
    // still left: a plain black border round a straight-edged picture, from the pick
    // alone (a layout too few of the run's frames share: Milfheim centres some art)
    for (n, (jpeg, _)) in picks.iter_mut().enumerate() {
        let Ok(img) = image::load_from_memory(jpeg) else { continue };
        if boxes.iter().any(|(r, _)| (r[2], r[3]) == (img.width(), img.height())) {
            continue; // cut already
        }
        let Some(r) = black_border(&img.to_luma8()) else { continue };
        if let Some(out) = crop_jpeg(&img, r) {
            log(format!("[border] pick {}: a black border round the picture cut off, {}x{} at {},{}", n + 1, r[2], r[3], r[0], r[1]));
            *jpeg = out;
            cut += 1;
        }
    }
    if cut > 0 {
        log(format!("[border] {cut} of {} picks had the game's frame around them", picks.len()));
    }
}

/// A plain black border round a picture with straight edges, from one shot: x, y, w, h.
/// The line inside each cut edge must be mostly picture (a character on a black
/// background has no straight edge), and the box the view's shape or even bars.
pub fn black_border(img: &GrayImage) -> Option<[u32; 4]> {
    let (w, h) = img.dimensions();
    let px = |x: u32, y: u32| img.get_pixel(x, y).0[0];
    let dark_share = |pts: &mut dyn Iterator<Item = (u32, u32)>| {
        let (mut n, mut d) = (0u32, 0u32);
        for (x, y) in pts {
            n += 1;
            d += (px(x, y) <= BAR_GREY) as u32;
        }
        d as f32 / n.max(1) as f32
    };
    let row_dark = |y: u32| dark_share(&mut (0..w).map(|x| (x, y))) >= BAR_SHARE;
    let col_dark = |x: u32| dark_share(&mut (0..h).map(|y| (x, y))) >= BAR_SHARE;
    let top = (0..h / 2).take_while(|&y| row_dark(y)).count() as u32;
    let bottom = (0..h / 2).take_while(|&y| row_dark(h - 1 - y)).count() as u32;
    let left = (0..w / 2).take_while(|&x| col_dark(x)).count() as u32;
    let right = (0..w / 2).take_while(|&x| col_dark(w - 1 - x)).count() as u32;
    // worth it: a band of at least 2% somewhere
    if (left.max(right) as f32) < 0.02 * w as f32 && (top.max(bottom) as f32) < 0.02 * h as f32 {
        return None;
    }
    let (x0, x1, y0, y1) = (left, w - right, top, h - bottom);
    if x1 <= x0 + 8 || y1 <= y0 + 8 {
        return None;
    }
    // straight edges: the first line of picture inside each cut side is mostly picture
    const EDGE: f32 = 0.6;
    let lit = |pts: &mut dyn Iterator<Item = (u32, u32)>| 1.0 - dark_share(pts) >= EDGE;
    if (top > 0 && !lit(&mut (x0..x1).map(|x| (x, y0))))
        || (bottom > 0 && !lit(&mut (x0..x1).map(|x| (x, y1 - 1))))
        || (left > 0 && !lit(&mut (y0..y1).map(|y| (x0, y))))
        || (right > 0 && !lit(&mut (y0..y1).map(|y| (x1 - 1, y))))
    {
        return None;
    }
    // a px in from each cut edge (JPEG ringing)
    let pad = |cut: u32| if cut > 0 { INSET_PX } else { 0 };
    let (x0, y0) = (x0 + pad(left), y0 + pad(top));
    let (bw, bh) = (x1 - pad(right) - x0, y1 - pad(bottom) - y0);
    if ((bw * bh) as f32) < MIN_BLACK_AREA * (w * h) as f32 {
        return None;
    }
    let (view, boxed) = (w as f32 / h as f32, bw as f32 / bh as f32);
    let even = |a: u32, b: u32, len: u32| a.abs_diff(b) as f32 <= BARS_EVEN * len as f32;
    let shape = (boxed / view - 1.0).abs() <= ASPECT_TOL || (even(top, bottom, h) && even(left, right, w));
    shape.then_some([x0, y0, bw, bh])
}

/// The box most cut picks got, with one of them.
fn most_common(boxes: &[([u32; 4], GrayImage)]) -> Option<([u32; 4], &GrayImage)> {
    boxes.iter().max_by_key(|(r, _)| boxes.iter().filter(|(q, _)| q == r).count()).map(|(r, g)| (*r, g))
}

/// The band outside `r` (x, y, w, h) is the same pixels in `img` as in `frame`, a shot
/// that has the game's frame: at least 95% of it, JPEG noise allowed.
pub fn same_frame(img: &GrayImage, frame: &GrayImage, r: [u32; 4]) -> bool {
    if img.dimensions() != frame.dimensions() {
        return false;
    }
    let (w, h) = img.dimensions();
    let [x0, y0, bw, bh] = r;
    // a few px clear of the cut: the art's own edge is blurred into it
    let m = INSET_PX + 2;
    let band = |x: u32, y: u32| x + m < x0 || x >= x0 + bw + m || y + m < y0 || y >= y0 + bh + m;
    let (mut n, mut same) = (0u32, 0u32);
    for y in 0..h {
        for x in 0..w {
            if band(x, y) {
                n += 1;
                same += ((img.get_pixel(x, y).0[0] as i32 - frame.get_pixel(x, y).0[0] as i32).abs() <= TOL_FULL) as u32;
            }
        }
    }
    // a band of a few px is no evidence
    n as f32 >= 0.02 * (w * h) as f32 && same as f32 >= LINE_SHARE * n as f32
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{imageops, Rgb, RgbImage};

    const W: u32 = 1280;
    const H: u32 = 720;

    /// Busy art, different per seed (blocks of colour, so it survives the 160x90 copy).
    fn art(seed: u32, w: u32, h: u32) -> RgbImage {
        RgbImage::from_fn(w, h, |x, y| {
            let v = (x / 24 * 37 + y / 24 * 91 + seed * 53).wrapping_mul(2654435761) >> 24;
            Rgb([v as u8, (v * 3 + seed) as u8, (v * 7 + seed * 5) as u8])
        })
    }

    /// The game's frame: black, or a checkerboard like the user's screenshots.
    fn frame(checker: bool) -> RgbImage {
        RgbImage::from_fn(W, H, |x, y| {
            if !checker {
                Rgb([0, 0, 0])
            } else if (x / 20 + y / 20) % 2 == 0 {
                Rgb([200, 200, 200])
            } else {
                Rgb([150, 150, 150])
            }
        })
    }

    /// Altered Destiny's layout: 1600x900 in 1920x1080, bottom centre, at 1280x720.
    fn inset(seed: u32, checker: bool) -> DynamicImage {
        let mut f = frame(checker);
        imageops::overlay(&mut f, &art(seed, 1066, 600), 107, 120);
        DynamicImage::ImageRgb8(f)
    }

    #[test]
    fn an_old_gallery_with_the_frame_is_told_apart() {
        let mut g: Vec<DynamicImage> = (0..5).map(|i| inset(i, false)).collect();
        g.push(full(9));
        assert_eq!(framed(&g), vec![true, true, true, true, true, false]);
        let clean: Vec<DynamicImage> = (0..5).map(full).collect();
        assert!(framed(&clean).iter().all(|f| !f));
        assert_eq!(framed(&g[..3]), vec![false; 3]); // too few to tell
    }

    fn full(seed: u32) -> DynamicImage {
        DynamicImage::ImageRgb8(art(seed, W, H))
    }

    fn smalls(imgs: &[DynamicImage]) -> Vec<Vec<f32>> {
        imgs.iter().map(small_of).collect()
    }

    fn boxed(target: &DynamicImage, run: &[DynamicImage]) -> Option<[u32; 4]> {
        let c = coarse(&small_of(target), &smalls(run))?;
        let sup: Vec<GrayImage> = c.support.iter().take(3).map(|&i| run[i].to_luma8()).collect();
        refine(&target.to_luma8(), &sup, &c)
    }

    #[test]
    fn an_inset_picture_loses_its_black_frame() {
        let run: Vec<DynamicImage> = (1..6).map(|s| inset(s, false)).chain((10..14).map(full)).collect();
        let r = boxed(&inset(0, false), &run).expect("a frame");
        assert!((107..=111).contains(&r[0]) && (120..=124).contains(&r[1]), "{r:?}");
        assert!(r[2] >= 1058 && r[2] <= 1066 && r[3] >= 592 && r[3] <= 600, "{r:?}");
    }

    #[test]
    fn a_checkered_frame_is_cut_too() {
        let run: Vec<DynamicImage> = (1..6).map(|s| inset(s, true)).collect();
        let r = boxed(&inset(0, true), &run).expect("a frame");
        assert!((107..=111).contains(&r[0]) && (120..=124).contains(&r[1]), "{r:?}");
    }

    #[test]
    fn a_full_screen_shot_is_left_alone() {
        let run: Vec<DynamicImage> = (1..6).map(|s| inset(s, false)).chain((10..14).map(full)).collect();
        assert!(boxed(&full(0), &run).is_none());
    }

    #[test]
    fn too_few_shots_with_the_frame_cut_nothing() {
        let run: Vec<DynamicImage> = (1..3).map(|s| inset(s, false)).chain((10..14).map(full)).collect();
        assert!(boxed(&inset(0, false), &run).is_none());
    }

    #[test]
    fn shots_of_one_room_sharing_a_side_are_not_a_frame() {
        // the same background, a character in a different place each time: the left
        // edge matches in every pair, but the box is not the view's shape
        let bg = art(7, W, H);
        let shot = |s: u32| {
            let mut f = bg.clone();
            imageops::overlay(&mut f, &art(100 + s, 300, H), 500 + (s as i64 % 3) * 200, 0);
            DynamicImage::ImageRgb8(f)
        };
        let run: Vec<DynamicImage> = (1..6).map(shot).collect();
        assert!(boxed(&shot(0), &run).is_none());
    }

    #[test]
    fn a_pick_with_the_same_frame_as_a_cut_one_is_cut_the_same() {
        let run: Vec<DynamicImage> = (1..6).map(|s| inset(s, false)).collect();
        let r = boxed(&inset(0, false), &run).expect("a frame");
        let frame = inset(0, false).to_luma8();
        assert!(same_frame(&inset(9, false).to_luma8(), &frame, r));
        // a full-screen shot, or another frame, is not the same
        assert!(!same_frame(&full(9).to_luma8(), &frame, r));
        assert!(!same_frame(&inset(9, true).to_luma8(), &frame, r));
    }

    #[test]
    fn a_black_border_is_found_on_one_shot() {
        // Milfheim: 1070x602 art centred, 60 px top, 58 bottom, 105 each side
        let mut f = frame(false);
        imageops::overlay(&mut f, &art(3, 1070, 602), 105, 60);
        let r = black_border(&DynamicImage::ImageRgb8(f).to_luma8()).expect("a border");
        assert!((105..=108).contains(&r[0]) && (60..=63).contains(&r[1]) && (1064..=1070).contains(&r[2]) && (596..=602).contains(&r[3]), "{r:?}");
        // full art: nothing
        assert!(black_border(&full(3).to_luma8()).is_none());
        // a character on black (a figure, no straight edge): nothing
        let mut f = frame(false);
        let figure = RgbImage::from_fn(300, 600, |x, y| {
            let half = 40.0 + 110.0 * (y as f32 / 600.0 * 3.14).sin();
            if ((x as f32) - 150.0).abs() < half { Rgb([220, 180, 160]) } else { Rgb([0, 0, 0]) }
        });
        imageops::overlay(&mut f, &figure, 490, 60);
        assert!(black_border(&DynamicImage::ImageRgb8(f).to_luma8()).is_none());
    }

    #[test]
    fn a_small_picture_in_a_black_canvas_is_cut() {
        // 16:9 art at 62% in a black 16:9 view: 39% of it
        let mut img = GrayImage::from_pixel(1280, 720, image::Luma([0]));
        for y in 135..585 {
            for x in 240..1040 {
                img.put_pixel(x, y, image::Luma([(60 + (x * 7 + y * 3) % 150) as u8]));
            }
        }
        let b = black_border(&img).expect("cut");
        assert_eq!(b, [242, 137, 796, 446]);
    }

    /// Art of another shape than the view, centred on black (`w` x `h` art).
    fn barred(seed: u32, w: u32, h: u32) -> DynamicImage {
        let mut f = frame(false);
        imageops::overlay(&mut f, &art(seed, w, h), ((W - w) / 2) as i64, ((H - h) / 2) as i64);
        DynamicImage::ImageRgb8(f)
    }

    #[test]
    fn letterbox_and_pillarbox_bars_are_cut() {
        // Warlord's 2.4:1 video: 90 px bars top and bottom
        let run: Vec<DynamicImage> = (1..6).map(|s| barred(s, W, 540)).collect();
        let r = boxed(&barred(0, W, 540), &run).expect("letterbox");
        assert!(r[0] <= 3 && (90..=94).contains(&r[1]) && r[2] >= W - 6 && (532..=540).contains(&r[3]), "{r:?}");
        // 4:3 art: bars each side
        let run: Vec<DynamicImage> = (1..6).map(|s| barred(s, 960, H)).collect();
        let r = boxed(&barred(0, 960, H), &run).expect("pillarbox");
        assert!((160..=164).contains(&r[0]) && r[1] <= 3 && (952..=960).contains(&r[2]), "{r:?}");
    }

    #[test]
    fn a_black_background_off_centre_is_not_bars() {
        // dark shots: a character on black, always left of centre: bars of uneven width
        let shot = |s: u32| {
            let mut f = frame(false);
            imageops::overlay(&mut f, &art(s, 500, H), 100, 0);
            DynamicImage::ImageRgb8(f)
        };
        let run: Vec<DynamicImage> = (1..6).map(shot).collect();
        assert!(boxed(&shot(0), &run).is_none());
    }
}
