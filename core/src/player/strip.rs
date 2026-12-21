//! The shots of one run: the extension panel's addPlayed / pickBest, and screens.py's
//! choose_best. An unusable frame (black, blank) is dropped; a duplicate of a kept
//! one replaces it if it scores higher, else is dropped. RPG Maker map frames with no
//! picture up count once per place (screens.py same_place).

use crate::shots::{self, Frame};
use crate::tab::Grab;
use crate::Log;
use serde_json::Value;
use std::path::PathBuf;
use std::time::Instant;

/// screens.py RPGM_NEAR / RPGM_PER_MAP: one place of a map is one shot.
const RPGM_NEAR: (i64, i64) = (10, 8);
const RPGM_PER_MAP: usize = 2;

pub struct Kept {
    pub frame: Frame,
    /// The full-size JPEG when the strip has no folder (CLI runs); else on disk (`file`).
    jpeg: Vec<u8>,
    pub file: Option<PathBuf>,
    /// A 480 px copy: what the local models, Claude and the window look at.
    pub preview: Vec<u8>,
    pub meta: Option<Value>,
    /// Play order (the gallery keeps it).
    pub order: u32,
    /// The namer's alt text, once it has looked.
    pub alt: Option<String>,
    /// The game's UI (dialogue box, quick menu, HUD) was hidden, or none was up.
    pub clean: bool,
    /// Seconds into the run.
    pub t: f32,
    /// What the engine says is shown: the place (Ren'Py background tag, RPG Maker map),
    /// the people (sprite tags / pictures), and whether it is a CG (full-screen art).
    pub place: Option<String>,
    pub people: Vec<String>,
    pub cg: bool,
    /// The local vision pass, once it ran.
    pub vision: Option<crate::vision::Analysis>,
    /// Which picture this is under its order (a better twin replaces it): matches the
    /// background analysis to the picture it was made of.
    pub gen: u64,
    /// the run's segment it was first taken in (0: the opening)
    pub seg: u8,
}

/// The local models during play: each kept picture (new or a twin that replaced one) is
/// analysed on a thread of its own while the game goes on, so choosing has little left.
pub struct Background {
    tx: std::sync::Mutex<Option<std::sync::mpsc::Sender<(u32, u64, image::DynamicImage)>>>,
    /// pictures handed over, and analysed (or unreadable)
    sent: std::sync::atomic::AtomicUsize,
    handled: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// dropped: what is left in the queue is not wanted
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    handle: std::sync::Mutex<Option<std::thread::JoinHandle<()>>>,
    done: std::sync::Arc<std::sync::Mutex<std::collections::HashMap<u32, (u64, crate::vision::Analysis)>>>,
}

impl Background {
    pub fn start(vision: std::sync::Arc<crate::vision::Vision>) -> Self {
        let (tx, rx) = std::sync::mpsc::channel::<(u32, u64, image::DynamicImage)>();
        let done: std::sync::Arc<std::sync::Mutex<std::collections::HashMap<u32, (u64, crate::vision::Analysis)>>> = Default::default();
        let out = done.clone();
        let handled = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (count, end) = (handled.clone(), cancel.clone());
        let handle = std::thread::Builder::new()
            .name("screens-vision".into())
            .spawn(move || {
                for (order, gen, img) in rx {
                    if end.load(std::sync::atomic::Ordering::Relaxed) {
                        break;
                    }
                    if let Ok(a) = vision.analyze(&img) {
                        let mut d = out.lock().unwrap();
                        if d.get(&order).map(|(g, _)| *g < gen).unwrap_or(true) {
                            d.insert(order, (gen, a));
                        }
                    }
                    count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
            })
            .ok();
        Background { tx: std::sync::Mutex::new(Some(tx)), sent: Default::default(), handled, cancel, handle: std::sync::Mutex::new(handle), done }
    }

    fn send(&self, order: u32, gen: u64, img: image::DynamicImage) {
        if let Some(tx) = self.tx.lock().unwrap().as_ref() {
            // the models look at 1280 px at most: a queue of full pictures takes gigabytes
            let img = if img.width().max(img.height()) > 1280 { img.resize(1280, 1280, image::imageops::FilterType::Triangle) } else { img };
            self.sent.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let _ = tx.send((order, gen, img));
        }
    }

    /// (analysed, handed over) while pictures wait; None when none does.
    pub fn waiting(&self) -> Option<(usize, usize)> {
        let (n, of) = (self.handled.load(std::sync::atomic::Ordering::Relaxed), self.sent.load(std::sync::atomic::Ordering::Relaxed));
        let alive = self.handle.lock().unwrap().as_ref().is_some_and(|h| !h.is_finished());
        (alive && n < of).then_some((n, of))
    }

    /// No more pictures: waits for the queue to drain (blocking), then the analyses by
    /// order, with the picture generation each was made of.
    pub fn finish(&self) -> std::collections::HashMap<u32, (u64, crate::vision::Analysis)> {
        self.tx.lock().unwrap().take();
        if let Some(h) = self.handle.lock().unwrap().take() {
            let _ = h.join();
        }
        std::mem::take(&mut *self.done.lock().unwrap())
    }
}

impl Drop for Background {
    fn drop(&mut self) {
        self.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

impl Kept {
    /// The full-size JPEG (from disk when the strip keeps them there).
    pub fn full(&self) -> std::io::Result<Vec<u8>> {
        match &self.file {
            Some(f) => std::fs::read(f),
            None => Ok(self.jpeg.clone()),
        }
    }
}

/// What the player knows about a shot besides its pixels.
#[derive(Default, Clone)]
pub struct ShotInfo {
    pub meta: Option<Value>,
    pub clean: bool,
    pub place: Option<String>,
    pub people: Vec<String>,
    pub cg: bool,
    /// the run's segment it was taken in (segments.rs; 0: the opening, or no segments)
    pub seg: u8,
}

/// A 480 px JPEG of a frame (the candidates' working copy, ~25 KB).
pub fn preview_of(img: &image::DynamicImage) -> Vec<u8> {
    let small = if img.width() > 480 { img.resize(480, 480, image::imageops::FilterType::Triangle) } else { img.clone() };
    let mut out = Vec::new();
    let _ = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 80).encode_image(&small.to_rgb8());
    out
}

pub struct Verdict {
    pub usable: bool,
    pub distinct: bool,
    pub fp: Vec<f32>,
}

pub struct Strip {
    engine: String,
    pub shots: Vec<Kept>,
    next: u32,
    /// where full-size shots go (None: kept in memory)
    dir: Option<PathBuf>,
    t0: Instant,
    gen: u64,
    /// the local models during play (the app, once they are ready)
    pub background: Option<std::sync::Arc<Background>>,
}

impl Strip {
    pub fn new(engine: &str) -> Self {
        Strip { engine: engine.to_string(), shots: Vec::new(), next: 0, dir: None, t0: Instant::now(), gen: 0, background: None }
    }

    /// Full-size shots to `dir` from now on (the app: memory stays flat with 200 candidates).
    pub fn keep_on_disk(&mut self, dir: PathBuf) {
        let _ = std::fs::create_dir_all(&dir);
        self.dir = Some(dir);
    }

    fn store(&self, order: u32, jpeg: Vec<u8>) -> (Vec<u8>, Option<PathBuf>) {
        if let Some(d) = &self.dir {
            let f = d.join(format!("{order:04}.jpg"));
            if std::fs::write(&f, &jpeg).is_ok() {
                return (Vec::new(), Some(f));
            }
        }
        (jpeg, None)
    }

    pub fn set_engine(&mut self, engine: &str) {
        self.engine = engine.to_string();
    }

    pub fn add(&mut self, grab: Grab, info: ShotInfo, log: &Log) -> Verdict {
        let meta = info.meta.clone();
        // a plain black border round the picture (bars, a small picture in a black
        // canvas) is cut as the shot is kept, from the shot alone: the window, the local
        // models and Claude see what is uploaded (it was cut only at upload). The game's
        // own drawn frame needs the run's other shots: cut at upload (border::crop_picks).
        let grab = match crate::border::black_border(&grab.image.to_luma8()) {
            Some(r) => match crate::border::crop_jpeg(&grab.image, r) {
                Some(jpeg) => Grab { image: grab.image.crop_imm(r[0], r[1], r[2], r[3]), jpeg },
                None => grab,
            },
            None => grab,
        };
        let frame = Frame::of(&grab.image);
        let st = frame.stats;
        let facts = format!("score {} b{:.0} c{:.0} d{:.1}", frame.score, st.brightness, st.contrast, st.detail);
        let mut verdict = Verdict { usable: frame.reason.is_none(), distinct: false, fp: frame.fp.clone() };
        if let Some(r) = frame.reason {
            log(format!("  frame: {r} ({facts})"));
            return verdict;
        }
        // a web build's low-res stand-in for an image still downloading: not the picture
        let blocky = shots::blockiness(&grab.image);
        if blocky >= shots::BLOCKY {
            log(format!("  frame: pixelated ({facts}, blocky {blocky:.2})"));
            verdict.usable = false;
            return verdict;
        }
        if let Some(why) = self.same_place(&meta) {
            log(format!("  frame: {why} (RPG Maker map, {facts})"));
            return verdict;
        }
        let limit = shots::dup_limit(&self.engine);
        let twin = self.shots.iter().position(|k| {
            shots::too_similar(&frame.fp, &k.frame.fp, limit)
                || (limit >= 16.0 && shots::shifted_diff(&frame.shift, &k.frame.shift) < shots::SHIFT_LIMIT)
        });
        if let Some(i) = twin {
            log(format!("  frame: duplicate of #{} ({facts}, diff {:.1})", i + 1, shots::mean_diff(&frame.fp, &self.shots[i].frame.fp)));
            // a clean twin beats one with the dialogue box whatever the score (the box's
            // text raised the score); else the higher score
            let old = &self.shots[i];
            if (info.clean && !old.clean) || (info.clean == old.clean && frame.score > old.frame.score) {
                let order = old.order;
                self.gen += 1;
                let gen = self.gen;
                if let Some(b) = &self.background {
                    b.send(order, gen, grab.image.clone());
                }
                let preview = preview_of(&grab.image);
                let (jpeg, file) = self.store(order, grab.jpeg);
                let k = &mut self.shots[i];
                k.frame = frame;
                k.jpeg = jpeg;
                k.file = file;
                k.preview = preview;
                k.meta = meta;
                k.clean = info.clean;
                k.place = info.place;
                k.people = info.people;
                k.cg = info.cg;
                k.vision = None;
                k.gen = gen;
            }
            return verdict;
        }
        self.next += 1;
        self.gen += 1;
        if let Some(b) = &self.background {
            b.send(self.next, self.gen, grab.image.clone());
        }
        let preview = preview_of(&grab.image);
        let (jpeg, file) = self.store(self.next, grab.jpeg);
        self.shots.push(Kept {
            frame,
            jpeg,
            file,
            preview,
            meta,
            order: self.next,
            alt: None,
            clean: info.clean,
            t: self.t0.elapsed().as_secs_f32(),
            place: info.place,
            people: info.people,
            cg: info.cg,
            seg: info.seg,
            vision: None,
            gen: self.gen,
        });
        log(format!("  frame: new #{} ({facts})", self.shots.len()));
        verdict.distinct = true;
        verdict
    }

    /// Why an RPG Maker map frame repeats the kept ones, or None.
    fn same_place(&self, meta: &Option<Value>) -> Option<&'static str> {
        let m = meta.as_ref()?;
        if is_set(&m["pic"]) || m["map"].is_null() {
            return None;
        }
        let on_map: Vec<&Value> = self
            .shots
            .iter()
            .filter_map(|k| k.meta.as_ref())
            .filter(|k| !is_set(&k["pic"]) && k["map"] == m["map"])
            .collect();
        if on_map.len() >= RPGM_PER_MAP {
            return Some("map-shown");
        }
        let (x, y) = (m["x"].as_i64().unwrap_or(0), m["y"].as_i64().unwrap_or(0));
        on_map
            .iter()
            .any(|k| (k["x"].as_i64().unwrap_or(0) - x).abs() <= RPGM_NEAR.0 && (k["y"].as_i64().unwrap_or(0) - y).abs() <= RPGM_NEAR.1)
            .then_some("duplicate")
    }

    /// The best `keep`, in play order: highest scores first, never two alike.
    pub fn pick_best(&self, keep: usize) -> Vec<&Kept> {
        let limit = shots::dup_limit(&self.engine);
        let mut order: Vec<&Kept> = self.shots.iter().collect();
        order.sort_by(|a, b| b.frame.score.partial_cmp(&a.frame.score).unwrap_or(std::cmp::Ordering::Equal));
        let mut kept: Vec<&Kept> = Vec::new();
        for s in order {
            if kept.len() >= keep {
                break;
            }
            if s.frame.reason.is_some() || shots::judge(&s.frame, kept.iter().map(|k| &k.frame), &self.engine).is_some() {
                continue;
            }
            let _ = limit;
            kept.push(s);
        }
        kept.sort_by_key(|k| k.order);
        kept
    }
}

fn is_set(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().unwrap_or(0.0) != 0.0,
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

#[cfg(test)]
mod border_tests {
    use super::*;

    #[test]
    fn a_black_border_is_cut_as_the_shot_is_kept() {
        let mut img = image::RgbImage::from_pixel(1280, 720, image::Rgb([0, 0, 0]));
        for y in 135..585 {
            for x in 240..1040 {
                img.put_pixel(x, y, image::Rgb([(60 + (x * 7 + y * 3) % 150) as u8, (90 + (x * 3) % 120) as u8, (40 + (y * 5) % 160) as u8]));
            }
        }
        let image = image::DynamicImage::ImageRgb8(img);
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 90).encode_image(&image).unwrap();
        let mut strip = Strip::new("renpy");
        let log: Log = std::sync::Arc::new(|_| {});
        strip.add(Grab { image, jpeg }, ShotInfo { clean: true, ..Default::default() }, &log);
        let kept = image::load_from_memory(&strip.shots[0].full().unwrap()).unwrap();
        assert_eq!((kept.width(), kept.height()), (796, 446));
    }
}
