//! The local vision pass: who is in a screenshot, judged on this computer.
//! See bsfg spec/screens-jev-rules.md, sections I and J.
//!
//! Four ONNX models, downloaded once into `<data>/models` (pinned revisions, sha256):
//! - anime person detector (deepghs, YOLO): the characters' boxes
//! - WD tagger v3, ConvNeXt (SmilingWolf, Danbooru tags): girls / boys, body and framing
//!   tags; once per shot (the SwinV2 one was 3x slower, about 1 s a run on the CPU)
//! - CCIP (deepghs): the same anime character across pictures
//! - CLIP ViT-B/32 image encoder: same scene; anime-or-3D and each crop's gender by fixed
//!   text prompts (computed offline, assets/*.f32)
//!
//! Speed (M3 Pro, CPU; CoreML refused the tagger and CCIP): tagger ~0.4-0.75 s, detector
//! ~60 ms, CLIP ~15 ms; CCIP ~0.5 s a crop, so it runs only for the women of shots that
//! passed the reject rules (`ccip_for`), at selection.
//!
//! The rules and thresholds were measured on the owner-reviewed evaluation set
//! (bench/eval, 201 shots of 9 games): with the ConvNeXt tagger at 0.35 a woman in the shot
//! is found 99% (anime) / 100% (3D) of the time; 0% / 11% of shots without one are counted,
//! which Claude's count (199/201 right) filters: a woman counts only when both agree. "Same woman" meets its target on 3D
//! only with Claude's grouping (or CCIP <= 0.10): 92% precision, 85% recall; on drawn
//! games CCIP <= 0.10 and CLIP crop >= 0.90 gives ~90% precision at ~33% recall, so it is
//! used only to avoid repeats it is sure of. Face models (YuNet, SFace) added nothing
//! and are not used.

use anyhow::{anyhow, Context, Result};
use image::{imageops::FilterType, DynamicImage, GenericImageView, Rgb, RgbImage};
use ndarray::{Array2, Array4};
use ort::session::Session;
use ort::value::TensorRef;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// One model file: where it is served (pinned revision) and what it must hash to.
pub struct ModelFile {
    pub path: &'static str,
    pub url: &'static str,
    pub sha256: &'static str,
    pub bytes: u64,
}

const HF: &str = "https://huggingface.co";
pub const MODELS: &[ModelFile] = &[
    ModelFile { path: "person.onnx", url: "deepghs/anime_person_detection/resolve/e39c744c22432ad01f91dd254fe2b02c8d878b8c/person_detect_v1.3_s/model.onnx", sha256: "6da88929438cd442e31e45ff4f934dd2d7eb9cf7a423c22885d650ee52550f90", bytes: 44_583_231 },
    ModelFile { path: "wd.onnx", url: "SmilingWolf/wd-convnext-tagger-v3/resolve/d39e46de298d27340111b64965e20b8185c407e6/model.onnx", sha256: "1b8a7abf13d9b8368267df47501d523789c4aeae66b2296ad98483239dfa32eb", bytes: 394_990_732 },
    ModelFile { path: "wd_tags.csv", url: "SmilingWolf/wd-convnext-tagger-v3/resolve/d39e46de298d27340111b64965e20b8185c407e6/selected_tags.csv", sha256: "298633d94d0031d2081c0893f29c82eab7f0df00b08483ba8f29d1e979441217", bytes: 308_468 },
    ModelFile { path: "ccip.onnx", url: "deepghs/ccip_onnx/resolve/eb2acdd29af1703388d3d0c04221add322bc9110/ccip-caformer-24-randaug-pruned/model_feat.onnx", sha256: "4ea118d16496274f4f6e08d3afc768cc592389e8f7f32f8732ce2215c228ac5f", bytes: 150_248_245 },
    ModelFile { path: "ccip_metrics.onnx", url: "deepghs/ccip_onnx/resolve/eb2acdd29af1703388d3d0c04221add322bc9110/ccip-caformer-24-randaug-pruned/model_metrics.onnx", sha256: "7e4646fdfbe369ad485b227ec47ac4092c98b8deef3af44e19fdbd8ba7bc25c1", bytes: 1_649 },
    ModelFile { path: "clip_vision.onnx", url: "Xenova/clip-vit-base-patch32/resolve/6b7c523703ae26e39be4b03774966f8571c7f523/onnx/vision_model_quantized.onnx", sha256: "583fd1110a514667812fee7d684952aaf82a99b959760c8d7dca7e0ab9839299", bytes: 89_117_001 },
];

/// CLIP text embeddings of "anime illustration / 2D drawn cartoon …" and "3D render /
/// Daz3D render …" (mean of 4 prompts each, normalised), computed once offline.
static STYLE: &[u8] = include_bytes!("../assets/style_prompts.f32");
/// CLIP text embeddings of "a photo of a woman / a picture of a girl …" and the same for
/// men (mean of 4 prompts each): a crop's gender (agrees with the tagger on 92% of crops).
static GENDER: &[u8] = include_bytes!("../assets/gender_prompts.f32");

// ------------------------------------------------------------------ thresholds (bench/eval)
/// A woman in the shot (the local half of "Claude and the local models agree"): the WD
/// girl tags on the whole image. High recall on purpose: Claude's count removes the rest.
pub const GIRL_IMAGE: f32 = 0.35;
/// A crop is a woman when CLIP puts it closer to the woman prompts than the man prompts.
pub const CROP_FEMALE_MARGIN: f32 = 0.0;
/// Same character by CCIP's difference model (lower = same)
pub const CCIP_SAME: f32 = 0.10;
/// Drawn games: CCIP alone over-merged; also require the crops to look alike to CLIP
pub const CLIP_CROP_SAME_ANIME: f32 = 0.90;
/// Whole-image CLIP similarity for a near-duplicate / same scene
pub const CLIP_DUPLICATE: f32 = 0.95;
pub const CLIP_SAME_SCENE: f32 = 0.85;
/// The WD child-type tags (child, loli, shota, aged_down) at this or above flag a shot for
/// the second look (curate::child_check); fired on 1 of the 201 owner-labelled shots.
pub const CHILD_TAG: f32 = 0.35;

const GIRLS: &[&str] = &["1girl", "2girls", "3girls", "4girls", "5girls", "6+girls", "multiple_girls"];
const BOYS: &[&str] = &["1boy", "2boys", "3boys", "4boys", "5boys", "6+boys", "multiple_boys"];
/// The owner's tags the local tagger can check (precision measured on bench/eval).
pub const LOCAL_TAGS: &[(&str, &[&str])] = &[
    ("breasts", &["breasts", "large_breasts", "medium_breasts", "huge_breasts", "small_breasts"]),
    ("large_breasts", &["large_breasts", "huge_breasts"]),
    ("cleavage", &["cleavage"]),
    ("buttocks", &["ass"]),
    ("thighs", &["thighs", "thick_thighs"]),
    ("nude_female", &["nude", "completely_nude", "nipples", "pussy"]),
    ("lingerie", &["lingerie", "bra", "panties", "underwear"]),
    ("bikini", &["bikini"]),
    ("close_up_face", &["close-up", "portrait"]),
    ("full_body_female", &["full_body"]),
    ("upper_body", &["upper_body"]),
    ("cowboy_shot", &["cowboy_shot"]),
    // never a picked shot: anyone tagged as a child
    ("child", &["child", "loli", "shota", "aged_down"]),
];

#[derive(Debug, Clone, serde::Serialize)]
pub struct Person {
    /// x0, y0, x1, y1 as shares of the image (0..1), so any copy of the shot can be cropped
    pub bx: [f32; 4],
    /// CLIP: woman prompts minus man prompts (> 0: a woman)
    pub female: f32,
    pub clip: Vec<f32>,
    /// CCIP feature, filled at selection for the shots that passed the rejects (ccip_for)
    #[serde(skip)]
    pub ccip: Option<Vec<f32>>,
}

impl Person {
    pub fn is_woman(&self) -> bool {
        self.female > CROP_FEMALE_MARGIN
    }
    pub fn area(&self) -> f32 {
        (self.bx[2] - self.bx[0]) * (self.bx[3] - self.bx[1])
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct Analysis {
    pub size: (u32, u32),
    pub girl: f32,
    pub boy: f32,
    /// a woman is in the shot (GIRL_IMAGE / GIRL_CROP rule)
    pub woman: bool,
    /// the owner's tags the tagger can check, 0..1
    pub tags: HashMap<String, f32>,
    pub persons: Vec<Person>,
    /// whole-image CLIP embedding (normalised)
    pub clip: Vec<f32>,
    /// > 0: looks like a 3D render, < 0: drawn / anime (CLIP prompts); decided per game
    pub style3d: f32,
}

impl Analysis {
    /// The crops CLIP calls a woman, left to right.
    pub fn women(&self) -> Vec<&Person> {
        let mut w: Vec<&Person> = self.persons.iter().filter(|p| p.is_woman()).collect();
        w.sort_by(|a, b| a.bx[0].partial_cmp(&b.bx[0]).unwrap_or(std::cmp::Ordering::Equal));
        w
    }

    /// The largest woman's share of the frame (close-up penalty).
    pub fn largest_woman_share(&self) -> f32 {
        self.women().iter().map(|p| p.area()).fold(0.0, f32::max)
    }
}

pub fn cosine(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

pub struct Vision {
    person: Mutex<Session>,
    wd: Mutex<Session>,
    ccip: Mutex<Session>,
    ccip_metrics: Mutex<Session>,
    clip: Mutex<Session>,
    names: HashMap<String, usize>,
    style: [Vec<f32>; 2],
    gender: [Vec<f32>; 2],
}

/// Downloads what is missing or broken; `progress(done_bytes, total_bytes)`.
pub async fn ensure_models(dir: &Path, progress: impl Fn(u64, u64)) -> Result<PathBuf> {
    let dir = dir.join("models");
    std::fs::create_dir_all(&dir)?;
    let total: u64 = MODELS.iter().map(|m| m.bytes).sum();
    let mut done = 0u64;
    let client = reqwest::Client::builder().timeout(std::time::Duration::from_secs(3600)).build()?;
    for m in MODELS {
        let path = dir.join(m.path);
        if path.metadata().map(|x| x.len() == m.bytes).unwrap_or(false) && verified(&path, m.sha256) {
            done += m.bytes;
            progress(done, total);
            continue;
        }
        let tmp = path.with_extension("part");
        let mut res = client.get(format!("{HF}/{}", m.url)).send().await?.error_for_status().with_context(|| format!("downloading {}", m.path))?;
        let mut f = std::fs::File::create(&tmp)?;
        let mut hash = Sha256::new();
        use std::io::Write;
        while let Some(chunk) = res.chunk().await? {
            f.write_all(&chunk)?;
            hash.update(&chunk);
            done += chunk.len() as u64;
            progress(done, total);
        }
        drop(f);
        let got: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
        if got != m.sha256 {
            let _ = std::fs::remove_file(&tmp);
            return Err(anyhow!("{}: downloaded file does not match (sha256 {got})", m.path));
        }
        std::fs::rename(&tmp, &path)?;
        std::fs::write(path.with_extension("ok"), m.sha256)?;
    }
    Ok(dir)
}

/// A file checked once: its hash is remembered next to it (hashing 450 MB each start is slow).
fn verified(path: &Path, sha: &str) -> bool {
    std::fs::read_to_string(path.with_extension("ok")).map(|s| s.trim() == sha).unwrap_or(false)
}

fn session(env: &ort::environment::Environment, path: &Path) -> Result<Session> {
    let mut b = Session::builder(env).map_err(|e| anyhow!("{e}"))?;
    // CoreML failed at run time on these models (dynamic input sizes: "Unable to compute
    // the prediction"), so the CPU by default; SCREENS_VISION_COREML=1 to try it
    #[cfg(target_os = "macos")]
    if std::env::var("SCREENS_VISION_COREML").as_deref() == Ok("1") {
        b = b.with_execution_providers([ort::ep::CoreML::default().build()]).map_err(|e| anyhow!("{e}"))?;
    }
    b = b.with_intra_threads(3).map_err(|e| anyhow!("{e}"))?;
    b.commit_from_file(path).with_context(|| format!("loading {}", path.display()))
}

static ENV: once_cell::sync::OnceCell<ort::environment::Environment> = once_cell::sync::OnceCell::new();

impl Vision {
    /// Loads the models from `<dir>` (ensure_models' result).
    pub fn load(dir: &Path) -> Result<Vision> {
        let env = ENV.get_or_try_init(|| ort::init().with_name("screens").build().map_err(|e| anyhow!("{e}")))?;
        let csv = std::fs::read_to_string(dir.join("wd_tags.csv"))?;
        let names = csv.lines().skip(1).enumerate().filter_map(|(i, l)| l.split(',').nth(1).map(|n| (n.to_string(), i))).collect();
        let floats = |b: &[u8]| -> Vec<f32> { b.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect() };
        let (style, gender) = (floats(STYLE), floats(GENDER));
        Ok(Vision {
            person: Mutex::new(session(env, &dir.join("person.onnx"))?),
            wd: Mutex::new(session(env, &dir.join("wd.onnx"))?),
            ccip: Mutex::new(session(env, &dir.join("ccip.onnx"))?),
            ccip_metrics: Mutex::new(session(env, &dir.join("ccip_metrics.onnx"))?),
            clip: Mutex::new(session(env, &dir.join("clip_vision.onnx"))?),
            names,
            style: [style[..512].to_vec(), style[512..1024].to_vec()],
            gender: [gender[..512].to_vec(), gender[512..1024].to_vec()],
        })
    }

    fn tag(&self, probs: &[f32], names: &[&str]) -> f32 {
        names.iter().filter_map(|n| self.names.get(*n).and_then(|&i| probs.get(i))).cloned().fold(0.0, f32::max)
    }

    /// Everything the selection needs about one screenshot (blocking: run off the async thread).
    pub fn analyze(&self, img: &DynamicImage) -> Result<Analysis> {
        let img = if img.width().max(img.height()) > 1280 { img.resize(1280, 1280, FilterType::Triangle) } else { img.clone() };
        let rgb = img.to_rgb8();
        let (w, h) = rgb.dimensions();
        let probs = self.wd(&rgb)?;
        let mut persons = Vec::new();
        for b in self.detect(&rgb)? {
            let (x0, y0) = (b[0].max(0.0) as u32, b[1].max(0.0) as u32);
            let (x1, y1) = ((b[2] as u32).min(w), (b[3] as u32).min(h));
            if x1 <= x0 + 16 || y1 <= y0 + 16 {
                continue;
            }
            let crop = image::imageops::crop_imm(&rgb, x0, y0, x1 - x0, y1 - y0).to_image();
            let clip = self.clip(&crop)?;
            persons.push(Person {
                bx: [x0 as f32 / w as f32, y0 as f32 / h as f32, x1 as f32 / w as f32, y1 as f32 / h as f32],
                female: cosine(&clip, &self.gender[0]) - cosine(&clip, &self.gender[1]),
                clip,
                ccip: None,
            });
        }
        let girl = self.tag(&probs, GIRLS);
        let woman = girl >= GIRL_IMAGE;
        let clip = self.clip(&rgb)?;
        let style3d = cosine(&clip, &self.style[1]) - cosine(&clip, &self.style[0]);
        Ok(Analysis {
            size: (w, h),
            girl,
            boy: self.tag(&probs, BOYS),
            woman,
            tags: LOCAL_TAGS.iter().map(|(k, names)| (k.to_string(), self.tag(&probs, names))).collect(),
            persons,
            clip,
            style3d,
        })
    }

    /// CCIP's difference between two crops (lower = same character).
    pub fn ccip_difference(&self, a: &[f32], b: &[f32]) -> Result<f32> {
        let mut x = Array2::<f32>::zeros((2, a.len()));
        for (i, v) in a.iter().enumerate() {
            x[[0, i]] = *v;
        }
        for (i, v) in b.iter().enumerate() {
            x[[1, i]] = *v;
        }
        let mut s = self.ccip_metrics.lock().unwrap();
        let out = s.run(ort::inputs![TensorRef::from_array_view(&x)?])?;
        let (_, d) = out[0].try_extract_tensor::<f32>()?;
        Ok(d[1])
    }

    fn run_nchw(&self, s: &Mutex<Session>, x: Array4<f32>) -> Result<(Vec<i64>, Vec<f32>)> {
        let mut s = s.lock().unwrap();
        let out = s.run(ort::inputs![TensorRef::from_array_view(&x)?])?;
        let (shape, data) = out[0].try_extract_tensor::<f32>()?;
        Ok((shape.iter().copied().collect(), data.to_vec()))
    }

    /// WD tagger: pad to a white square, 448 px, BGR 0-255, NHWC.
    fn wd(&self, rgb: &RgbImage) -> Result<Vec<f32>> {
        let (w, h) = rgb.dimensions();
        let side = w.max(h);
        let mut sq = RgbImage::from_pixel(side, side, Rgb([255, 255, 255]));
        image::imageops::overlay(&mut sq, rgb, ((side - w) / 2) as i64, ((side - h) / 2) as i64);
        let r = image::imageops::resize(&sq, 448, 448, FilterType::CatmullRom);
        let mut x = Array4::<f32>::zeros((1, 448, 448, 3));
        for (px, py, p) in r.enumerate_pixels() {
            x[[0, py as usize, px as usize, 0]] = p[2] as f32;
            x[[0, py as usize, px as usize, 1]] = p[1] as f32;
            x[[0, py as usize, px as usize, 2]] = p[0] as f32;
        }
        Ok(self.run_nchw(&self.wd, x)?.1)
    }

    /// Person boxes (x0, y0, x1, y1, score): letterbox to 640 (multiples of 32), YOLO, NMS.
    fn detect(&self, rgb: &RgbImage) -> Result<Vec<[f32; 5]>> {
        let (w, h) = rgb.dimensions();
        let r = 640.0 / w.max(h) as f32;
        let (nw, nh) = (((w as f32) * r).round() as u32, ((h as f32) * r).round() as u32);
        let (pw, ph) = (nw.div_ceil(32) * 32, nh.div_ceil(32) * 32);
        let resized = image::imageops::resize(rgb, nw, nh, FilterType::Triangle);
        let mut x = Array4::<f32>::from_elem((1, 3, ph as usize, pw as usize), 114.0 / 255.0);
        for (px, py, p) in resized.enumerate_pixels() {
            for c in 0..3 {
                x[[0, c, py as usize, px as usize]] = p[c] as f32 / 255.0;
            }
        }
        let (shape, out) = self.run_nchw(&self.person, x)?;
        let n = shape[2] as usize; // (1, 5, N): cx, cy, w, h, score
        let mut boxes: Vec<[f32; 5]> = (0..n)
            .filter(|&i| out[4 * n + i] >= 0.324)
            .map(|i| {
                let (cx, cy, bw, bh) = (out[i], out[n + i], out[2 * n + i], out[3 * n + i]);
                [(cx - bw / 2.0) / r, (cy - bh / 2.0) / r, (cx + bw / 2.0) / r, (cy + bh / 2.0) / r, out[4 * n + i]]
            })
            .collect();
        boxes.sort_by(|a, b| b[4].partial_cmp(&a[4]).unwrap_or(std::cmp::Ordering::Equal));
        let mut kept: Vec<[f32; 5]> = Vec::new();
        for b in boxes {
            if kept.iter().all(|k| iou(k, &b) < 0.7) {
                kept.push(b);
            }
        }
        Ok(kept)
    }

    /// CCIP feature of a picture that is one character (eval and tests).
    pub fn ccip_of(&self, rgb: &RgbImage) -> Result<Vec<f32>> {
        self.ccip_feature(rgb)
    }

    /// CCIP feature of one person in a shot (any size copy: the box is in shares).
    pub fn ccip_for(&self, img: &DynamicImage, p: &Person) -> Result<Vec<f32>> {
        let (w, h) = (img.width() as f32, img.height() as f32);
        let (x0, y0) = ((p.bx[0] * w) as u32, (p.bx[1] * h) as u32);
        let (x1, y1) = (((p.bx[2] * w) as u32).min(img.width()), ((p.bx[3] * h) as u32).min(img.height()));
        let crop = img.crop_imm(x0, y0, x1.saturating_sub(x0).max(1), y1.saturating_sub(y0).max(1)).to_rgb8();
        self.ccip_feature(&crop)
    }

    /// CCIP feature: 384x384, (x/255 - 0.5) / 0.5, NCHW.
    fn ccip_feature(&self, rgb: &RgbImage) -> Result<Vec<f32>> {
        let r = image::imageops::resize(rgb, 384, 384, FilterType::Triangle);
        let mut x = Array4::<f32>::zeros((1, 3, 384, 384));
        for (px, py, p) in r.enumerate_pixels() {
            for c in 0..3 {
                x[[0, c, py as usize, px as usize]] = (p[c] as f32 / 255.0 - 0.5) / 0.5;
            }
        }
        Ok(self.run_nchw(&self.ccip, x)?.1)
    }

    /// CLIP image embedding (normalised): shortest side 224, centre crop, CLIP mean/std.
    fn clip(&self, rgb: &RgbImage) -> Result<Vec<f32>> {
        const MEAN: [f32; 3] = [0.48145466, 0.4578275, 0.40821073];
        const STD: [f32; 3] = [0.26862954, 0.26130258, 0.27577711];
        let (w, h) = rgb.dimensions();
        let s = 224.0 / w.min(h) as f32;
        let (nw, nh) = (((w as f32 * s).round() as u32).max(224), ((h as f32 * s).round() as u32).max(224));
        let r = image::imageops::resize(rgb, nw, nh, FilterType::CatmullRom);
        let c = image::imageops::crop_imm(&r, (nw - 224) / 2, (nh - 224) / 2, 224, 224).to_image();
        let mut x = Array4::<f32>::zeros((1, 3, 224, 224));
        for (px, py, p) in c.enumerate_pixels() {
            for ch in 0..3 {
                x[[0, ch, py as usize, px as usize]] = (p[ch] as f32 / 255.0 - MEAN[ch]) / STD[ch];
            }
        }
        let mut e = self.run_nchw(&self.clip, x)?.1;
        let n = e.iter().map(|v| v * v).sum::<f32>().sqrt().max(1e-9);
        e.iter_mut().for_each(|v| *v /= n);
        Ok(e)
    }
}

fn iou(a: &[f32; 5], b: &[f32; 5]) -> f32 {
    let (x0, y0, x1, y1) = (a[0].max(b[0]), a[1].max(b[1]), a[2].min(b[2]), a[3].min(b[3]));
    let inter = (x1 - x0).max(0.0) * (y1 - y0).max(0.0);
    let area = |r: &[f32; 5]| (r[2] - r[0]) * (r[3] - r[1]);
    inter / (area(a) + area(b) - inter + 1e-9)
}

/// The same woman in two crops, by the local models alone. 3D games add Claude's
/// grouping (`claude_same`); drawn games need CCIP and CLIP to agree.
pub fn same_woman(game_is_3d: bool, ccip_difference: f32, a: &Person, b: &Person, claude_same: bool) -> bool {
    if game_is_3d {
        claude_same || ccip_difference <= CCIP_SAME
    } else {
        ccip_difference <= CCIP_SAME && cosine(&a.clip, &b.clip) >= CLIP_CROP_SAME_ANIME
    }
}

/// The game's style from its shots' votes (one shot is not reliable; a game is).
pub fn game_is_3d(analyses: &[&Analysis]) -> bool {
    let votes = analyses.iter().filter(|a| a.style3d > 0.0).count();
    votes * 2 > analyses.len()
}

/// The image's (width, height) — re-exported for callers that keep only the analysis.
pub fn dims(img: &DynamicImage) -> (u32, u32) {
    img.dimensions()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn person(clip: Vec<f32>) -> Person {
        Person { bx: [0.0; 4], female: 0.1, ccip: None, clip }
    }

    #[test]
    fn same_woman_rules() {
        let a = person(vec![1.0, 0.0]);
        let b = person(vec![0.95, 0.312]);
        let far = person(vec![0.0, 1.0]);
        // 3D: Claude's grouping or a close CCIP difference
        assert!(same_woman(true, 0.5, &a, &far, true));
        assert!(same_woman(true, 0.08, &a, &far, false));
        assert!(!same_woman(true, 0.2, &a, &b, false));
        // drawn: CCIP and CLIP must agree; Claude alone is not enough
        assert!(same_woman(false, 0.08, &a, &b, false));
        assert!(!same_woman(false, 0.08, &a, &far, true));
        assert!(!same_woman(false, 0.3, &a, &b, true));
    }

    #[test]
    fn prompt_vectors_are_unit_vectors() {
        for bytes in [STYLE, GENDER] {
            let f: Vec<f32> = bytes.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
            assert_eq!(f.len(), 1024);
            for v in [&f[..512], &f[512..]] {
                let n: f32 = v.iter().map(|x| x * x).sum::<f32>().sqrt();
                assert!((n - 1.0).abs() < 1e-3, "{n}");
            }
        }
    }
}
