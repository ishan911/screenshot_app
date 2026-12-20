//! The auto-player: the extension's player/session.js (itself a port of
//! pghub_scrapper screens.py's rules driver, class Session), method for method, so a
//! fix found in either can be carried over by name. Engines are in their own files
//! (renpy.rs, rpgm.rs, dom.rs, generic.rs); the AI tester and play memory in ai.rs.
//!
//! The extension's panel judged and kept shots (addPlayed / pickBest); here that is
//! the Strip below.

mod dom;
mod generic;
mod renpy;
mod rpgm;
pub mod segments;
pub mod state;
pub mod strip;

use crate::api::Game;
use crate::js;
use crate::shots;
use crate::tab::{self, GameTab};
use crate::Log;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
pub use strip::{Kept, Strip};
use segments::{SegKind, SegReport, SEG_OVER};
use tokio::time::sleep;

/// Why play ended early: out of time, stopped, the game broke. Not a failure of the app.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct Stop(pub String);

pub type R<T> = std::result::Result<T, Stop>;

pub fn stop<T>(why: impl Into<String>) -> R<T> {
    Err(Stop(why.into()))
}

/// What a run came to.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Outcome {
    pub reason: String,
    pub seconds: u64,
    pub distinct: u32,
    pub frames: u32,
    pub lines: u32,
    pub engine: String,
    /// played, out_of_time, stopped, unresponsive, loop, broken_load
    pub outcome: String,
    /// per segment (segments.rs), when the run played in segments
    pub segments: Vec<SegReport>,
}

/// Live numbers for the UI's row and worker card.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct Progress {
    pub engine: String,
    pub lines: u32,
    pub distinct: u32,
    pub seconds_left: u64,
    /// "2/4 skip": the segment playing, when the run plays in segments
    pub segment: Option<String>,
}

pub type OnProgress = Arc<dyn Fn(Progress) + Send + Sync>;

/// A shot kept as new (its strip number, a small JPEG of it, its score): the app
/// shows the run's shots as they come.
pub type OnShot = Arc<dyn Fn(usize, Vec<u8>, f32) + Send + Sync>;

/// Hooks the player calls when the rules are stuck (the AI tester, play memory).
/// None: rules only.
#[async_trait::async_trait]
pub trait Helper: Send + Sync {
    /// A screen the rules cannot move: one action tried, or false.
    async fn unstuck(&self, s: &mut Session) -> bool;
}

pub struct Session {
    pub tab: GameTab,
    pub game: Game,
    pub log: Log,
    pub progress: OnProgress,
    pub stopped: Arc<AtomicBool>,
    /// set by the app's memory guard: end play now, keep the shots (not a stop)
    pub finish_now: Arc<AtomicBool>,
    pub strip: Strip,
    pub helper: Option<Arc<dyn Helper>>,
    /// Distinct shots to collect before stopping (None: keep x 2, as screens.py). The app
    /// sets 200: a wide pool for choosing a varied gallery.
    pub pool: Option<u32>,
    pub on_shot: Option<OnShot>,
    /// when the last distinct shot came (the dry stop); None until the story plays
    distinct_at: Option<Instant>,
    /// play in segments (segments.rs): the opening, then later parts reached by playing
    /// on without shots; off: one stretch from the start
    pub segments: bool,
    pub opening_share: f32,
    seg: Option<SegState>,
    seg_reports: Vec<SegReport>,

    pub engine: String,
    pub bridge: bool,
    /// where the bridge said Start is (a game whose Start the bridge blocks is reloaded
    /// and started by this click alone)
    pub start_at: Option<(f64, f64)>,
    pub vw: f64,
    pub vh: f64,
    deadline: Instant,
    /// seconds added to the deadline once, while new shots still come (EXTRA_SECS)
    extra: std::sync::atomic::AtomicU64,
    /// when play began (run), for the empty stop
    started: Instant,
    timeouts: u32,
    stall_seconds: u64,
    max_backtracks: u32,

    // renpy
    picks: usize,
    button_streak: u32,
    ch_tried: HashMap<String, HashSet<String>>,
    restarts: u32,
    menu_tries: usize,
    btn_clicks: HashMap<String, u32>,
    popup_escapes: HashMap<String, u32>,
    // dom
    dom_clicks: HashMap<String, i32>,
    dom_pages: HashSet<String>,
    dom_empty: u32,
    dom_misses: u32,
    dom_blind: bool,
    // rpgm
    rm_tried: HashMap<i64, HashMap<String, u32>>,
    rm_maps: Vec<i64>,
    rm_free: u32,
    rm_choice_waits: u32,
    rm_same: u32,
    rm_texts: HashSet<String>,
    rm_choices: HashMap<String, usize>,
    // generic
    hover_targets: Vec<(f64, f64)>,
    /// screens where a hover sweep found nothing (not swept again)
    hover_empty: Vec<Vec<f32>>,
    dead_spots: HashMap<String, u32>,
    /// the screen where OCR read no choice menu, or its pick did nothing (generic.rs ocr_choice)
    pub ocr_dead: Option<Vec<f32>>,
    /// choices read by OCR: how often each was clicked
    pub ocr_picked: HashMap<String, u32>,
    seen_fps: Vec<Vec<f32>>,
    space_dead: Option<Vec<f32>>,
    idle_moves: u32,
    fast_set: bool,
    pub fast_on: bool,
    /// Ren'Py's skip mode is on (renpy_skip), and how many tries in a row moved nothing
    rp_skipping: bool,
    rp_skip_fails: u32,
    /// statements Ren'Py's skip went past
    pub skipped: u64,
    // checkpoints
    cps: Vec<Checkpoint>,
    cp_keys: HashSet<String>,
    backtracks: u32,

    pub n: u32,
    pub files: u32,
    pub distinct: u32,
    pub lines: u32,
    pub moved: Instant,
    pub new_at: Instant,
    /// the quiet spell (its `new_at`, or `distinct_at`) a plain Enter was already tried in
    enter_tried: Option<Instant>,
    /// the last time the tester was asked because no new shot came (hand_over: NoShot)
    ai_at: Option<Instant>,
    last: Option<Vec<f32>>,
    pub same: u32,
    tracker: state::Tracker,
    last_progress: Instant,
    /// set where a run is ended for a tester's reason (unresponsive, loop, broken_load)
    pub outcome: Option<&'static str>,
}

/// The segment playing.
struct SegState {
    idx: u8,
    of: u8,
    kind: SegKind,
    last: bool,
    start: Instant,
    len_s: u64,
    /// the play time of the whole run, at its start (the opening's cap)
    run_s: u64,
    /// no shots until then (a skip stretch)
    skip_until: Option<Instant>,
    from_distinct: u32,
    pool: u32,
    first_shot: Option<Instant>,
}

struct Checkpoint {
    data: (String, Value),
    options: usize,
    used: usize,
}

/// Distinct shots kept before a dry spell may end the run, and how long the dry spell
/// is (spec/screens-jev-rules.md G).
pub const DRY_AFTER: u32 = 60;
pub const DRY_SECS: u64 = 90;
/// Nothing new at all for this long ends the run whatever it kept (a run once clicked
/// a gallery's tabs for its whole time; the tester and backtracks had their turns).
pub const DRY_ANY_SECS: u64 = 240;

/// Not one new shot this long into a run ends it. The first new shot came within 133 s
/// in 99% of 439 runs (app logs, Nov 16-19), 2 after 150 s; runs with none played on
/// to the 5 min budget (32 of them) and kept nothing.
pub const EMPTY_SECS: u64 = 150;

pub fn empty_stop(distinct: u32, secs: u64) -> bool {
    distinct == 0 && secs >= EMPTY_SECS
}

/// Why play ended when the app's memory guard asked the game to finish.
pub const FINISHED_FOR_MEMORY: &str = "finished early: the game took too much memory";

/// The run has enough shots and none came for a while: the game gives no more.
pub fn dry_stop(distinct: u32, dry_secs: u64) -> bool {
    distinct >= DRY_AFTER && dry_secs >= DRY_SECS
}

/// Mean difference of two tiny frames (0-255 per channel).
fn tiny_diff(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 255.0;
    }
    a.iter().zip(b).map(|(x, y)| (x - y).abs()).sum::<f32>() / a.len() as f32
}

pub fn now() -> Instant {
    Instant::now()
}

pub async fn ms(n: u64) {
    sleep(Duration::from_millis(n)).await
}

fn words(text: &str) -> Vec<String> {
    let re = regex::Regex::new(r"[a-z0-9]+").unwrap();
    re.find_iter(&text.to_lowercase()).map(|m| m.as_str().to_string()).collect()
}

/// "{b}CHEATS{/b}" -> "CHEATS": Ren'Py text tags out of a button's label.
fn strip_tags(text: &str) -> String {
    regex::Regex::new(r"\{[^}]*\}").unwrap().replace_all(text, "").trim().to_string()
}

impl Session {
    pub fn new(tab: GameTab, game: Game, log: Log, progress: OnProgress, stopped: Arc<AtomicBool>) -> Self {
        let engine = game.engine.clone().unwrap_or_default();
        Session {
            tab,
            strip: Strip::new(&engine),
            game,
            log,
            progress,
            stopped,
            finish_now: Arc::default(),
            helper: None,
            pool: None,
            distinct_at: None,
            segments: false,
            opening_share: segments::OPENING_SHARE,
            seg: None,
            seg_reports: Vec::new(),
            on_shot: None,
            engine: "html".into(),
            bridge: false,
            start_at: None,
            vw: crate::chrome::VIEW_W as f64,
            vh: crate::chrome::VIEW_H as f64,
            deadline: now() + Duration::from_secs(3600),
            extra: std::sync::atomic::AtomicU64::new(0),
            started: now(),
            timeouts: 0,
            stall_seconds: 180,
            max_backtracks: 6,
            picks: 0,
            button_streak: 0,
            ch_tried: HashMap::new(),
            restarts: 0,
            menu_tries: 0,
            btn_clicks: HashMap::new(),
            popup_escapes: HashMap::new(),
            dom_clicks: HashMap::new(),
            dom_pages: HashSet::new(),
            dom_empty: 0,
            dom_misses: 0,
            dom_blind: false,
            rm_tried: HashMap::new(),
            rm_maps: Vec::new(),
            rm_free: 0,
            rm_choice_waits: 0,
            rm_same: 0,
            rm_texts: HashSet::new(),
            rm_choices: HashMap::new(),
            hover_targets: Vec::new(),
            hover_empty: Vec::new(),
            dead_spots: HashMap::new(),
            ocr_dead: None,
            ocr_picked: HashMap::new(),
            seen_fps: Vec::new(),
            space_dead: None,
            idle_moves: 0,
            fast_set: false,
            fast_on: false,
            rp_skipping: false,
            rp_skip_fails: 0,
            skipped: 0,
            cps: Vec::new(),
            cp_keys: HashSet::new(),
            backtracks: 0,
            n: 0,
            files: 0,
            distinct: 0,
            lines: 0,
            moved: now(),
            new_at: now(),
            enter_tried: None,
            ai_at: None,
            last: None,
            same: 0,
            tracker: state::Tracker::default(),
            last_progress: now(),
            outcome: None,
        }
    }

    pub fn say(&self, line: impl Into<String>) {
        (self.log)(line.into())
    }

    // ---------------------------------------------------------------- page access

    pub async fn eval(&self, expr: &str) -> Option<Value> {
        self.tab.eval(expr, true).await
    }

    pub async fn ev(&self, name: &str, arg: Option<Value>) -> Option<Value> {
        self.tab.ev_named(name, arg).await
    }

    pub async fn truthy(&self, name: &str, arg: Option<Value>) -> bool {
        is_truthy(&self.ev(name, arg).await)
    }

    async fn refresh_view(&mut self) {
        if let Some(v) = self.eval("({w: innerWidth, h: innerHeight})").await {
            if let (Some(w), Some(h)) = (v["w"].as_f64(), v["h"].as_f64()) {
                if w > 0.0 {
                    self.vw = w;
                    self.vh = h;
                    self.tab.vw = w;
                    self.tab.vh = h;
                }
            }
        }
    }

    // ---------------------------------------------------------------- input

    pub async fn tap(&self, x: f64, y: f64) -> R<()> {
        self.check_stop()?;
        self.tab.tap(x, y).await;
        Ok(())
    }

    pub async fn press(&self, k: &tab::Key) -> R<()> {
        self.check_stop()?;
        self.tab.press(k).await;
        Ok(())
    }

    async fn click(&self, step: usize) -> R<()> {
        let spots = js::value("SPOTS").as_array().cloned().unwrap_or_default();
        let s = &spots[step % spots.len().max(1)];
        let (fx, fy) = (s[0].as_f64().unwrap_or(0.5), s[1].as_f64().unwrap_or(0.5));
        self.tap(self.vw * fx, self.vh * fy).await
    }

    // ---------------------------------------------------------------- frames

    pub async fn tiny(&self) -> Option<Vec<f32>> {
        self.tab.tiny().await
    }

    pub async fn sharp(&self) -> Option<Vec<f32>> {
        self.tab.sharp().await
    }

    /// Until the frame differs from `before`, at most `cap` s; then `settle` ms.
    pub async fn wait_change(&self, before: &Option<Vec<f32>>, cap: f64, min_diff: f32, settle: u64) -> bool {
        let end = now() + Duration::from_secs_f64(cap);
        while now() < end {
            ms(200).await;
            let cur = self.tiny().await;
            let changed = match (before, &cur) {
                (Some(b), Some(c)) => shots::mean_diff(c, b) > min_diff || shots::local_change(b, c),
                _ => true,
            };
            if changed {
                ms(settle).await;
                return true;
            }
        }
        false
    }

    pub async fn changed(&self, before: &Option<Vec<f32>>, cap: f64) -> bool {
        self.wait_change(before, cap, 3.0, 350).await
    }

    async fn sharp_change(&self, before: &Option<Vec<f32>>, cap: f64, settle: u64) -> bool {
        let end = now() + Duration::from_secs_f64(cap);
        while now() < end {
            ms(40).await;
            let cur = self.sharp().await;
            if cur.is_none() || before.is_none() {
                continue;
            }
            if tab::sharp_differs(before.as_deref(), cur.as_deref(), 0.0002) {
                if settle > 0 {
                    ms(settle).await;
                }
                return true;
            }
        }
        false
    }

    async fn steady(&self, cap: f64) {
        let end = now() + Duration::from_secs_f64(cap);
        let mut last = self.sharp().await;
        while now() < end {
            ms(150).await;
            let cur = self.sharp().await;
            if !tab::sharp_differs(last.as_deref(), cur.as_deref(), 0.0002) {
                return;
            }
            last = cur;
        }
    }

    /// A screen never seen in this game resets the stall timer (`new_at`; an animated
    /// screen can pass this every step, see `hand_over`).
    pub async fn progressed(&mut self) -> bool {
        let Some(q) = self.sharp().await else { return false };
        if !self.seen_fps.iter().all(|f| tab::sharp_differs(Some(f), Some(&q), 0.002)) {
            return false;
        }
        if self.seen_fps.len() >= 400 {
            self.seen_fps.remove(0);
        }
        self.seen_fps.push(q);
        self.moved = now();
        self.new_at = now();
        self.idle_moves = 0;
        true
    }

    async fn moved_somewhere(&mut self) -> bool {
        if self.progressed().await {
            return true;
        }
        self.idle_moves += 1;
        false
    }

    fn keys_idle(&self) -> bool {
        self.idle_moves as u64 >= js::value("IDLE_MOVES").as_u64().unwrap_or(6)
    }

    pub fn check_stop(&self) -> R<()> {
        if self.stopped.load(Ordering::Relaxed) {
            return stop("stopped");
        }
        Ok(())
    }

    pub fn check_time(&self) -> R<()> {
        self.check_stop()?;
        if self.finish_now.load(Ordering::Relaxed) {
            return stop(FINISHED_FOR_MEMORY);
        }
        // a segment before the last: its time or its share of the pool ends it, and play
        // goes on in the next one
        let in_seg = self.seg.as_ref().map(|s| !s.last).unwrap_or(false);
        if in_seg && (self.seg_due() || self.seg_full()) {
            return stop(SEG_OVER);
        }
        let extra = self.extra.load(Ordering::Relaxed);
        if now() > self.deadline + Duration::from_secs(extra) {
            // still finding new shots: once, a few more minutes (Cummy Bender ran out of
            // time with its last new shot 47 s before the end)
            let fresh = self.distinct_at.map(|t| now().duration_since(t).as_secs() <= EXTRA_IF_SHOT_WITHIN).unwrap_or(false);
            if extra == 0 && fresh && self.pool.is_some() && !in_seg {
                self.extra.store(EXTRA_SECS, Ordering::Relaxed);
                self.say(format!("[play] out of time but new shots still come: {} more minutes", EXTRA_SECS / 60));
            } else {
                return stop("ran out of time");
            }
        }
        // a pool (the app): full, or dry (enough shots and nothing new for a while);
        // checked inside the bursts too, so they stop at the pool
        if let Some(pool) = self.pool {
            if self.distinct >= pool {
                return stop(format!("the pool is full ({pool} shots)"));
            }
            // no shots in a skip stretch, by design: not dry
            let dry = if self.skipping() { 0 } else { self.distinct_at.map(|t| now().duration_since(t).as_secs()).unwrap_or(0) };
            if dry_stop(self.distinct, dry) || dry >= DRY_ANY_SECS {
                if in_seg {
                    return stop(SEG_OVER);
                }
                return stop(format!("no new shot for {dry}s with {} kept", self.distinct));
            }
            if empty_stop(self.distinct, now().duration_since(self.started).as_secs()) {
                return stop(format!("no new shot in the first {EMPTY_SECS}s"));
            }
        }
        Ok(())
    }

    pub fn tick(&self) {
        (self.progress)(Progress {
            engine: self.engine.clone(),
            lines: self.lines,
            distinct: self.distinct,
            seconds_left: (self.deadline + Duration::from_secs(self.extra.load(Ordering::Relaxed))).saturating_duration_since(now()).as_secs(),
            segment: self.seg.as_ref().map(|s| format!("{}/{} {}", s.idx + 1, s.of, if self.skipping() { "skip" } else if s.kind == SegKind::Opening { "opening" } else { "later" })),
        });
    }

    // ---------------------------------------------------------------- segments

    /// In a skip stretch: play on, no shots.
    fn skipping(&self) -> bool {
        self.seg.as_ref().and_then(|s| s.skip_until).map(|t| now() < t).unwrap_or(false)
    }

    /// Play had to be got going again (a backtrack, the tester): what comes next is new
    /// ground, so the skip stretch ends and it is shot (House Chores: the branch a
    /// backtrack opened, 4 new shots without segments, went by unshot in a skip).
    fn end_skip(&mut self, why: &str) {
        if self.skipping() {
            if let Some(s) = self.seg.as_mut() {
                s.skip_until = Some(now());
            }
            self.say(format!("[seg] {why}: skip ended early"));
        }
    }

    fn seg_due(&self) -> bool {
        let Some(s) = &self.seg else { return false };
        let el = now().duration_since(s.start).as_secs();
        match s.kind {
            SegKind::Opening => segments::opening_over(el, s.len_s, s.first_shot.map(|t| t.duration_since(s.start).as_secs()), s.run_s),
            SegKind::Skip => el >= s.len_s,
        }
    }

    fn seg_full(&self) -> bool {
        self.seg.as_ref().map(|s| self.distinct.saturating_sub(s.from_distinct) >= s.pool).unwrap_or(false)
    }

    /// The run in segments (segments.rs): the opening, then each later one plays on
    /// without shots for a stretch and shoots after. A segment's own stop (its time, its
    /// pool, a dry spell) moves to the next; any other stop ends the run.
    async fn play_segments(&mut self, budget: u32, keep: u32) -> R<()> {
        let plan = segments::plan(self.opening_share);
        let run_s = self.deadline.saturating_duration_since(now()).as_secs();
        let pool = self.pool.unwrap_or(keep * 2);
        let of = plan.len();
        for (i, seg) in plan.iter().enumerate() {
            let last = i + 1 == of;
            let left = self.deadline.saturating_duration_since(now()).as_secs();
            if left == 0 {
                break;
            }
            let shares: Vec<f32> = plan[i..].iter().map(|s| s.share).collect();
            let len_s = if last { left } else { segments::slice(left, &shares) };
            let skip = if seg.kind == SegKind::Skip { segments::skip_secs(len_s) } else { 0 };
            let start = now();
            self.seg = Some(SegState {
                idx: i as u8,
                of: of as u8,
                kind: seg.kind,
                last,
                start,
                len_s,
                run_s,
                skip_until: (skip > 0).then(|| start + Duration::from_secs(skip)),
                from_distinct: self.distinct,
                pool: segments::pool_for(pool, seg.share, last),
                first_shot: None,
            });
            // the choices saved and the stuck tracker carry on: a segment (~50 s) is
            // shorter than the 60 s quiet before a backtrack, so resetting them at each
            // start kept a stuck game stuck (House Chores: 4 shots, 12 without segments
            // where a backtrack got it going)
            let kind = if seg.kind == SegKind::Opening { "opening" } else { "later" };
            let skip_note = if skip > 0 { format!(", the first {skip}s played without shots") } else { String::new() };
            self.say(format!("[seg {}/{of}] {kind}: {len_s}s{skip_note}", i + 1));
            let from = self.distinct;
            let res = self.play(budget, keep).await;
            let ended = match &res {
                Ok(()) => "done".to_string(),
                Err(Stop(w)) => w.clone(),
            };
            self.say(format!("[seg {}/{of}] ended ({ended}): {} new shots", i + 1, self.distinct - from));
            self.seg_reports.push(SegReport { kind, seconds: start.elapsed().as_secs(), skipped: skip, distinct: self.distinct - from, ended });
            match res {
                Err(Stop(w)) if w == SEG_OVER => continue,
                other => return other,
            }
        }
        Ok(())
    }

    // ---------------------------------------------------------------- fast text

/// Before Start, how long (s, from the menus' first step) a silent Ren'Py bridge
/// is waited for: 4 tries (~18 s) gave up on 565 runs, mostly while the game still
/// loaded, and only 35 of them saw the bridge answer later.
pub const BRIDGE_WAIT_SECS: u64 = 60;

/// Ren'Py's image cache cap, MB (see fast_text).
pub const RENPY_CACHE_MB: u32 = 64;

    async fn fast_text(&mut self) {
        if self.engine == "renpy" && self.bridge && !self.fast_set {
            if self.rpy(js::script("RENPY_FAST_TEXT"), 4000).await == Some(Value::Bool(true)) {
                self.fast_set = true;
                self.fast_on = true;
                self.say("[fast] Ren'Py: instant text, no transitions");
                // Ren'Py's image cache (its default 300 MB of decoded images, in the game's
                // wasm heap and as GPU textures) capped at RENPY_CACHE_MB. bench 2026-11-30,
                // 4 games 2 per Chrome: 6.81 -> 5.56 GB (-18%; GPU 2.93 -> 2.07 GB), kept
                // and lines the same; 32 MB saved only 0.18 GB more. SCREENS_RENPY_CACHE_MB
                // overrides (0: Ren'Py's own size).
                let mb = std::env::var("SCREENS_RENPY_CACHE_MB").ok().and_then(|v| v.parse::<u32>().ok()).unwrap_or(Self::RENPY_CACHE_MB);
                if mb > 0 {
                    let code = format!(
                        "import renpy\nrenpy.config.image_cache_size_mb = {mb}\nc = renpy.display.im.cache\nif hasattr(c, 'cache_limit'):\n    c.cache_limit = {mb} * 1024 * 1024 // 4\nif hasattr(c, 'cleanout'):\n    c.cleanout()\nresult = getattr(c, 'cache_limit', -1)"
                    );
                    let r = self.rpy(&code, 4000).await;
                    self.say(&format!("[memory] Ren'Py image cache {mb} MB: {r:?}"));
                }
            }
        } else if self.engine == "rpgm" {
            if is_truthy(&self.eval("!!(window.Window_Message && Window_Message.prototype.__fastText)").await) {
                self.fast_on = true;
            } else if self.truthy("RPGM_FAST_TEXT_JS", None).await {
                self.fast_on = true;
                self.say("[fast] RPG Maker: messages shown whole");
            }
        }
    }

    // ---------------------------------------------------------------- checkpoints

    async fn cp_save(&mut self) -> Option<(String, Value)> {
        let i = self.cps.len() + self.backtracks as usize * 100 + self.cp_keys.len();
        if self.engine == "renpy" && self.bridge {
            let ident = self.rpy(js::script("RENPY_CP_SAVE"), 4000).await?;
            return Some(("renpy".into(), ident));
        }
        if self.engine == "rpgm" {
            return self.truthy("RPGM_CP_SAVE_JS", Some(json!(i))).await.then(|| ("rpgm".into(), json!(i)));
        }
        if self.engine == "html" {
            if let Some(n) = self.ev("SUGARCUBE_CP_SAVE_JS", None).await.filter(|v| is_truthy(&Some(v.clone()))) {
                return Some(("sugarcube".into(), n));
            }
        }
        None
    }

    async fn cp_restore(&mut self, data: &(String, Value)) -> bool {
        let before = self.tiny().await;
        let ok = match data.0.as_str() {
            "renpy" => {
                let code = js::script("RENPY_CP_LOAD").replace("%r", &py_repr(&data.1));
                matches!(self.rpy(&code, 4000).await, Some(Value::Number(n)) if n.as_i64().unwrap_or(-1) >= 0)
            }
            "rpgm" => self.truthy("RPGM_CP_LOAD_JS", Some(data.1.clone())).await,
            "sugarcube" => self.truthy("SUGARCUBE_CP_LOAD_JS", Some(data.1.clone())).await,
            _ => false,
        };
        if ok {
            self.changed(&before, 3.0).await;
        }
        ok
    }

    pub async fn checkpoint(&mut self, key: String, options: usize) {
        if options < 2 || self.cp_keys.contains(&key) {
            return;
        }
        let Some(data) = self.cp_save().await else { return };
        self.cp_keys.insert(key);
        if self.cps.len() >= 12 {
            self.cps.remove(0);
        }
        self.say(format!("[back] checkpoint at a choice of {options} ({})", data.0));
        self.cps.push(Checkpoint { data, options, used: 1 });
    }

    async fn backtrack(&mut self, why: &str) -> bool {
        while let Some(cp) = self.cps.last() {
            if self.backtracks >= self.max_backtracks {
                break;
            }
            if cp.used >= cp.options {
                self.cps.pop();
                continue;
            }
            self.backtracks += 1;
            let (used, options, data) = (cp.used, cp.options, cp.data.clone());
            self.say(format!("[back] {why}: back to a choice, option {} of {options}", used + 1));
            if self.cp_restore(&data).await {
                if let Some(cp) = self.cps.last_mut() {
                    cp.used += 1;
                }
                self.moved = now();
                self.end_skip("back to a choice");
                return true;
            }
            self.say("[back] could not go back there");
            self.cps.pop();
        }
        false
    }

    async fn stall_check(&mut self) -> R<()> {
        let stalled = now().duration_since(self.moved).as_secs() > self.stall_seconds;
        if stalled && !self.backtrack(&format!("nothing new for {}s", self.stall_seconds)).await {
            return stop(format!("no new screen for {}s", self.stall_seconds));
        }
        Ok(())
    }

    // ---------------------------------------------------------------- shots



    /// The screen as the next frame, judged into the strip.
    pub async fn snap(&mut self) -> R<bool> {
        // a skip stretch: no shots; at its end, the dry and AI timers start over
        if let Some(s) = self.seg.as_mut() {
            if let Some(t) = s.skip_until {
                if now() < t {
                    return Ok(false);
                }
                s.skip_until = None;
                self.distinct_at = Some(now());
                self.new_at = now();
                self.say("[seg] skip over: shooting");
            }
        }
        self.renpy_skip_off().await;
        // a Ren'Py web build draws a blocky stand-in until an image has downloaded
        if self.engine == "renpy" && self.bridge {
            self.renpy_downloads().await;
        }
        // the art without the game's UI: dialogue box, quick menu, HUD (put back after)
        let hidden = self.hide_ui().await?;
        let clip = if self.engine == "rpgm" { self.canvas_clip().await } else { None };
        let shot = self.tab.grab(None, 90, clip).await;
        let tags = self.shot_tags().await;
        self.show_ui(&hidden).await?;
        let shot = match shot {
            Ok(s) => {
                self.timeouts = 0;
                s
            }
            Err(_) => {
                self.timeouts += 1;
                if self.timeouts >= 3 {
                    return stop("the game stopped rendering");
                }
                return Ok(false);
            }
        };
        if let Some(err) = self.ev("ERROR_JS", None).await.and_then(|v| v.as_str().map(str::to_string)).filter(|s| !s.is_empty()) {
            self.say(format!("frame dropped, error on screen: {}", err.chars().take(80).collect::<String>()));
            return Ok(false);
        }
        // never a server's or browser's error page in a gallery
        if let Some(what) = crate::health::error_page(&self.eval(crate::health::PAGE_JS).await.unwrap_or_default()) {
            self.say(format!("frame dropped: an error page (\"{what}\")"));
            return Ok(false);
        }
        self.files += 1;
        let meta = if self.engine == "rpgm" { self.ev("RPGM_PLACE_JS", None).await } else { None };
        let seg = self.seg.as_ref().map(|s| s.idx).unwrap_or(0);
        let info = strip::ShotInfo { meta, clean: hidden.clean, place: tags.0, people: tags.1, cg: tags.2, seg };
        let v = self.strip.add(shot, info, &self.log);
        if v.usable {
            self.n += 1; // black / empty frames do not use up the budget
        }
        if v.distinct {
            self.distinct += 1;
            self.moved = now();
            self.distinct_at = Some(now());
            if let Some(s) = self.seg.as_mut() {
                s.first_shot.get_or_insert(now());
            }
            if let (Some(cb), Some(k)) = (&self.on_shot, self.strip.shots.last()) {
                cb(self.strip.shots.len(), k.preview.clone(), k.frame.score);
            }
        } else {
            self.stall_check().await?;
        }
        self.same = match &self.last {
            Some(l) if shots::too_similar(&v.fp, l, 6.0) => self.same + 1,
            _ => 0,
        };
        self.last = Some(v.fp);
        self.tick();
        Ok(true)
    }

    /// Hide the game's UI for a screenshot, per engine. `clean`: it is hidden (or there
    /// was none to hide, as far as we can tell).
    async fn hide_ui(&mut self) -> R<Hidden> {
        let mut h = Hidden { clean: true, key_h: false, rpgm: false, html: false };
        // a text box has the keys: H would be typed into it ("hhh" as a name)
        if self.input_up().await.is_some() {
            h.clean = false;
            return Ok(h);
        }
        match self.engine.as_str() {
            "renpy" if self.bridge => {
                // setting _windows_hidden from the bridge did not hide the window (The
                // Awakening: box still in the shot); H runs the game's own hide_windows,
                // and the bridge checks it took
                self.press(&tab::KEY_H).await?;
                h.key_h = true;
                if self.fast_on {
                    // transitions off: the hide shows on the next frames; asked until it
                    // took (was a fixed 300 ms per shot)
                    let _ = self.eval(js::TWO_FRAMES_JS).await;
                    let until = now() + Duration::from_millis(400);
                    h.clean = loop {
                        match self.rpy(renpy::RENPY_UI_HIDDEN, 2000).await {
                            None => break true,
                            Some(v) if is_truthy(&Some(v.clone())) => break true,
                            Some(_) if now() >= until => break false,
                            Some(_) => ms(30).await,
                        }
                    };
                    let _ = self.eval(js::TWO_FRAMES_JS).await;
                } else {
                    ms(300).await;
                    let _ = self.eval(js::TWO_FRAMES_JS).await;
                    h.clean = match self.rpy(renpy::RENPY_UI_HIDDEN, 2000).await {
                        Some(v) => is_truthy(&Some(v)),
                        None => true,
                    };
                }
                if !h.clean {
                    self.say("[shot] the dialogue box would not hide: marked");
                }
            }
            "renpy" => {
                h.clean = self.hide_with_h().await?;
                h.key_h = true;
            }
            "rpgm" => {
                h.rpgm = is_truthy(&self.eval(js::RPGM_HIDE_UI_JS).await);
                let _ = self.eval(js::TWO_FRAMES_JS).await;
            }
            "html" => {
                h.html = is_truthy(&self.eval(js::HTML_HIDE_UI_JS).await);
                let _ = self.eval(js::TWO_FRAMES_JS).await;
            }
            _ => {}
        }
        Ok(h)
    }

    /// Ren'Py without the bridge: H hides the windows. Clean when the bottom of the
    /// screen (where the text box is) changed, or when nothing there was to hide.
    async fn hide_with_h(&mut self) -> R<bool> {
        let before = self.tiny().await;
        self.press(&tab::KEY_H).await?;
        ms(300).await;
        let after = self.tiny().await;
        Ok(match (before, after) {
            (Some(b), Some(a)) => {
                // 32x18 RGB: the bottom 5 rows
                let d: f32 = (13 * 32 * 3..18 * 32 * 3).map(|i| (a[i] - b[i]).abs()).sum::<f32>() / (5.0 * 32.0 * 3.0);
                d > 2.5 || !self.dialogue_up().await
            }
            _ => false,
        })
    }

    async fn show_ui(&mut self, h: &Hidden) -> R<()> {
        if h.key_h {
            self.press(&tab::KEY_H).await?;
        }
        if h.rpgm {
            let _ = self.eval(js::RPGM_SHOW_UI_JS).await;
        }
        if h.html {
            let _ = self.eval(js::HTML_SHOW_UI_JS).await;
        }
        Ok(())
    }

    /// What the engine says is on screen: (place, people, is a CG).
    async fn shot_tags(&mut self) -> (Option<String>, Vec<String>, bool) {
        match self.engine.as_str() {
            "renpy" if self.bridge => {
                let names: Vec<String> = self
                    .rpy(renpy::RENPY_SIG, 3000)
                    .await
                    .and_then(|v| v.get(1).and_then(Value::as_str).map(str::to_string))
                    .map(|s| s.split('|').filter(|x| !x.is_empty()).map(str::to_string).collect())
                    .unwrap_or_default();
                shot_tags_renpy(&names)
            }
            "rpgm" => {
                let v = self.eval(js::RPGM_TAGS_JS).await.unwrap_or_default();
                let place = v["map"].as_i64().map(|m| format!("map {m} {}", v["name"].as_str().unwrap_or("")).trim().to_string());
                // pictures are art, except the ones a game draws its UI with (House
                // Chores: "1Msg_Box", "8IntroText1"); RPG Maker does not say who is shown
                let ui = regex::Regex::new(r"(?i)msg|text|box|button|frame|window|ui|hud|menu|cursor|icon").unwrap();
                let art = v["pics"].as_array().map(|a| a.iter().filter_map(|p| p.as_str()).any(|p| !ui.is_match(p))).unwrap_or(false);
                (place, Vec::new(), art)
            }
            _ => (None, Vec::new(), false),
        }
    }

    /// RPG Maker draws at its own size in the middle: shoot just that.
    async fn canvas_clip(&self) -> Option<[f64; 4]> {
        let r = self
            .eval("(() => { const c = document.querySelector('#GameCanvas, canvas'); if (!c) return null; const b = c.getBoundingClientRect(); return [b.x, b.y, b.width, b.height]; })()")
            .await?;
        let a: Vec<f64> = r.as_array()?.iter().filter_map(Value::as_f64).collect();
        (a.len() == 4 && a[2] > 100.0 && a[3] > 100.0).then(|| [a[0], a[1], a[2], a[3]])
    }

    // ---------------------------------------------------------------- loading, menus

    async fn detect_engine(&self) -> String {
        if self.truthy("RPGM_DETECT_JS", None).await {
            return "rpgm".into();
        }
        let html = self
            .eval("document.documentElement.outerHTML.slice(0, 300000)")
            .await
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default();
        let has = |p: &str| regex::Regex::new(p).map(|r| r.is_match(&html)).unwrap_or(false);
        let tagged = self.game.engine.as_deref().unwrap_or("");
        if has(r"rpg_core\.js|rmmz_core\.js") {
            "rpgm".into()
        // newer Ren'Py web builds have no renpy-pre.js and no id="presplash" (Rightful
        // Ownership, tagged html in the catalog): their bridge and menu give them away
        } else if tagged == "renpy" || has(r#"renpy-pre\.js|id=["']presplash|renpy_exec|ContextContainer"#) {
            "renpy".into()
        } else if has(js::script("GODOT_HTML")) {
            "canvas".into()
        } else if tagged == "unity" || has("createUnityInstance|UnityLoader") {
            "canvas".into()
        } else {
            "html".into()
        }
    }

    async fn wait_loaded(&mut self, cap: f64) -> R<()> {
        let end = now() + Duration::from_secs_f64(cap);
        if self.engine == "rpgm" {
            while now() < end {
                self.check_stop()?;
                if let Some(st) = self.rm_state().await {
                    if !is_truthy(&Some(st["boot"].clone())) && is_truthy(&Some(st["ready"].clone())) {
                        self.fast_text().await;
                        ms(1500).await;
                        return Ok(());
                    }
                }
                ms(1000).await;
            }
            return Ok(());
        }
        if self.engine == "renpy" {
            while now() < end {
                self.check_stop()?;
                if is_truthy(&self.eval("!document.getElementById('presplash')").await) {
                    self.eval("(() => { const s = document.createElement('style'); s.textContent = '#ContextContainer{display:none!important}'; document.head.appendChild(s); })()").await;
                    ms(1500).await;
                    return Ok(());
                }
                ms(1000).await;
            }
            return Ok(());
        }
        let mut last: Option<Vec<f32>> = None;
        // a page that has not changed for this many checks is as loaded as it gets
        // (a plain page never shows the contrast below; it waited out all 120 s)
        let mut still = 0;
        while now() < end {
            self.check_stop()?;
            ms(1000).await;
            if self.truthy("RPGM_DETECT_JS", None).await {
                // RPG Maker MZ's index.html loads only js/main.js: found only now
                self.engine = "rpgm".into();
                self.say("[engine] RPG Maker found at run time");
                let left = end.saturating_duration_since(now()).as_secs_f64().max(5.0);
                return Box::pin(self.wait_loaded(left)).await;
            }
            let cur = self.tiny().await;
            if let (Some(c), Some(l)) = (&cur, &last) {
                if shots::mean_diff(c, l) < 2.0 {
                    still += 1;
                    if std_of(c) > 9.0 || still >= 8 {
                        return Ok(());
                    }
                } else {
                    still = 0;
                }
            }
            last = cur;
        }
        Ok(())
    }

    /// Some (older, Python 2) Ren'Py web builds ignore Start once the bridge has run code
    /// (Rightful Ownership, Grandma's House 4): reload, and start with the click alone,
    /// without the bridge from here on.
    async fn restart_without_bridge(&mut self) -> R<()> {
        let Some((x, y)) = self.start_at else { return Ok(()) };
        self.say("[renpy] Start did nothing after the bridge ran: reloading and starting without it");
        self.reload_without_bridge().await?;
        // Start read off the menu once it is back: a tap at once at Start's place hit
        // the loading screen (Superpowered takes 20-30 s to its menu), its change passed
        // for a start, and the hover sweep then opened Load: Load, Return, Load all run
        if self.start_by_ocr(10).await? {
            return Ok(());
        }
        let before = self.tiny().await;
        self.tap(x, y).await?;
        if self.changed(&before, 6.0).await {
            self.say("[renpy] started without the bridge");
        } else {
            self.say("[renpy] Start did nothing after the reload either");
        }
        Ok(())
    }

    /// The page reloaded with the bridge off for the rest of the run: nothing of ours
    /// queued in the game (renpy_exec runs one command at a time, in order, and a
    /// timed-out call stays queued until the game takes it).
    async fn reload_without_bridge(&mut self) -> R<()> {
        self.bridge = false;
        let _ = self.eval("location.reload()").await;
        ms(2000).await;
        self.wait_loaded(60.0).await?;
        ms(3000).await;
        Ok(())
    }

    /// Without the bridge: Start (New Game, Begin, Play) read off the screen and
    /// clicked; the hover sweep alone clicked whatever came first (Superpowered: Load
    /// Game, and the run sat on an empty load screen).
    /// Whether a Start was read and clicked; `tries` reads 3 s apart.
    async fn start_by_ocr(&mut self, tries: usize) -> R<bool> {
        for _ in 0..tries {
            self.check_time()?;
            let Ok(g) = self.tab.grab(None, 80, None).await else { return Ok(false) };
            let at = tokio::task::spawn_blocking(move || crate::ocr::find_start(&g.image)).await.ok().flatten();
            if let Some((fx, fy)) = at {
                let (x, y) = (fx as f64 * self.vw, fy as f64 * self.vh);
                let before = self.tiny().await;
                self.say(format!("[renpy] start (read on screen) @{x:.0},{y:.0}"));
                self.tap(x, y).await?;
                if self.changed(&before, 6.0).await {
                    self.start_at = Some((x, y));
                    return Ok(true);
                }
                self.say("[renpy] that Start did nothing");
                return Ok(false);
            }
            // the menu may still be coming up after the reload (its music, a fade;
            // Superpowered: 20-30 s, and 3 reads in 9 s missed it)
            ms(3000).await;
        }
        self.say("[renpy] no Start read on screen: playing on with keys and clicks");
        Ok(false)
    }

    async fn guide_menus(&mut self, latest_episode: bool, max_steps: usize) -> R<()> {
        let t0 = now();
        self.fast_text().await;
        if self.bridge {
            let mut started = false;
            let mut silent = 0;
            let mut steps = 0;
            // the main menu as it was when Start was clicked
            let mut menu: Option<Vec<f32>> = None;
            while steps < max_steps * 2 {
                self.check_time()?;
                let Some(st) = self.rstate().await else {
                    if !self.bridge {
                        break;
                    }
                    // before Start the game is mostly still loading (Jev saw "loading"
                    // on 264 of these, a menu on 83): the bridge answers once Ren'Py runs
                    if !started && t0.elapsed().as_secs() < Self::BRIDGE_WAIT_SECS {
                        ms(500).await;
                        continue;
                    }
                    // the bridge stops answering in some games once the story starts
                    // (Rightful Ownership's disclaimer after Start): each try waited 4 s
                    // and the whole run went by on the menu. Play on with keys and clicks.
                    silent += 1;
                    if silent >= if started { 2 } else { 1 } {
                        if !started {
                            // silent from the first call: our calls (fast_text, the state)
                            // wait in the game's queue and run once it takes them, and an
                            // old web build then ignores Start for good (Pongo Delta at
                            // 1 fps: Jev, the doctor, keys and clicks on a dead Start for
                            // 4 minutes). A clean page, without the bridge.
                            self.say(format!("[renpy] the bridge did not answer in {}s: reloading and playing without it", Self::BRIDGE_WAIT_SECS));
                            self.reload_without_bridge().await?;
                            self.start_by_ocr(10).await?;
                            return Ok(());
                        }
                        self.say("[renpy] the bridge does not answer here: playing on with keys and clicks");
                        // silent right after Start with the menu still up (Grandma's House
                        // 4: a highlight passed the 4 s check, then nothing): the same old
                        // web build that ignores Start once the bridge ran code
                        if started {
                            let now_fp = self.tiny().await;
                            if let (Some(m), Some(n)) = (&menu, &now_fp) {
                                if tiny_diff(m, n) < 4.0 {
                                    return self.restart_without_bridge().await;
                                }
                            }
                        }
                        return Ok(());
                    }
                    ms(500).await;
                    continue;
                };
                silent = 0;
                steps += 1;
                let before = self.tiny().await;
                let did = self.renpy_step(&st, latest_episode).await?;
                if did == "start" {
                    started = true;
                    menu = before.clone();
                }
                if did == "story" || (started && (did == "choice" || did == "button")) {
                    return Ok(());
                }
                let moved = self.changed(&before, if did == "start" { 4.0 } else { 2.0 }).await;
                if did == "start" && !moved && self.start_at.is_some() {
                    return self.restart_without_bridge().await;
                }
            }
            if self.bridge {
                return Ok(());
            }
        }
        if self.engine == "rpgm" {
            return self.rm_start().await;
        }
        if self.engine == "html" {
            self.dom_step().await?;
        }
        Ok(())
    }

    // ---------------------------------------------------------------- playing

    async fn advance(&mut self, step: usize) -> R<bool> {
        if self.engine == "rpgm" {
            return self.rm_step().await;
        }
        if self.engine == "html" && !self.dom_blind {
            if self.dom_step().await? {
                return Ok(true);
            }
            let before = self.tiny().await;
            self.press(&tab::SPACE).await?;
            return Ok(self.changed(&before, 1.0).await);
        }
        if self.space(1.5, true).await? {
            return Ok(true);
        }
        let before = self.tiny().await;
        self.click(step).await?;
        if step % 3 == 0 {
            self.press(&tab::ENTER).await?;
        }
        Ok(self.changed(&before, 2.0).await)
    }

    async fn play(&mut self, shots: u32, keep: u32) -> R<()> {
        let mut attempts = 0u32;
        self.moved = now();
        self.new_at = now();
        self.distinct_at = Some(now());
        self.fast_text().await;
        while self.n < shots && attempts < shots * 6 && (keep == 0 || self.distinct < self.pool.unwrap_or(keep * 2)) {
            attempts += 1;
            let (distinct0, lines0) = (self.distinct, self.lines);
            self.check_time()?;
            self.tick();
            if let Some(err) = self.ev("ERROR_JS", None).await.and_then(|v| v.as_str().map(str::to_string)).filter(|s| !s.is_empty()) {
                return stop(format!("game error: {}", err.chars().take(120).collect::<String>()));
            }
            if attempts > shots * 3 {
                break;
            }
            // a skip stretch on Ren'Py: the engine's own skip mode, not lines one by one
            if self.skipping() && self.engine == "renpy" && self.bridge && self.rp_skip_fails < 5 {
                if self.renpy_skip().await? {
                    continue;
                }
            } else {
                self.renpy_skip_off().await;
            }
            // a name box the game waits on (H, Space and clicks never answer it)
            if self.engine != "rpgm" && self.answer_input().await? {
                continue;
            }
            if self.dialogue_up().await {
                let went = if self.engine == "rpgm" {
                    self.burst_engine(120).await?
                } else if self.bridge {
                    self.burst_renpy(120).await?
                } else {
                    self.burst(120).await?
                };
                if went > 0 {
                    continue;
                }
            }
            // two lines on per shot, so consecutive shots are further apart in the story
            let mut did = Vec::new();
            for _ in 0..2 {
                if self.answer_choice().await? {
                    did.push("choice");
                    continue;
                }
                if self.advance(attempts as usize).await? {
                    did.push("advanced");
                } else if self.unstick().await? {
                    did.push("unstuck");
                } else {
                    did.push("stuck");
                }
            }
            self.say(format!("[step {attempts}] {}", did.join(", ")));
            let new_screen = self.progressed().await;
            // the page itself turned into an error page (a crash, a redirect): the
            // health gate's verdict, not something to play
            if let Some(what) = crate::health::error_page(&self.eval(crate::health::PAGE_JS).await.unwrap_or_default()) {
                self.outcome = Some("broken_load");
                return stop(format!("the page became an error page: \"{what}\""));
            }
            // is it going anywhere? (state.rs: escalate, then unresponsive / loop)
            let progress = new_screen || self.distinct > distinct0 || self.lines > lines0;
            if progress {
                self.last_progress = now();
            }
            let fp = self.tiny().await.map(|t| grey_of(&t));
            let quiet = now().duration_since(self.last_progress).as_secs();
            let verdict = self.tracker.step(fp, progress, quiet);
            if !progress {
                self.say(format!("[tester] no progress: {} step(s), {quiet}s, {} screen(s)", self.tracker.steps_without(), self.tracker.screens()));
            }
            match verdict {
                state::Verdict::Fine => {}
                state::Verdict::Escalate => {
                    self.say("[tester] nothing new for a while: looking closer");
                    if let Some(h) = self.helper.clone() {
                        if h.unstuck(self).await {
                            self.new_at = now();
                            self.last_progress = now();
                            self.end_skip("the tester moved it on");
                            continue;
                        }
                    }
                    if self.backtrack("no progress").await {
                        self.tracker.reset();
                        continue;
                    }
                }
                state::Verdict::Loop => {
                    if self.backtrack("going round in a loop").await {
                        self.tracker.reset();
                        self.last_progress = now();
                        continue;
                    }
                    self.outcome = Some("loop");
                    return stop(format!("going round in a loop: the same {} screens, nothing new", self.tracker.screens()));
                }
                state::Verdict::Unresponsive => {
                    self.outcome = Some("unresponsive");
                    return stop(format!("the game does not respond: {} steps of different actions changed nothing", state::GIVE_UP_AFTER));
                }
            }
            // the rules found nothing new for a minute: the tester's turn (not on RPG
            // Maker, whose screens take engine keys); canvas games (Unity, Godot) give
            // the rules little to hold on to: sooner
            let after = if self.engine == "canvas" { 20 } else { 60 };
            let since = |t: Instant| now().duration_since(t).as_secs();
            let since_shot = if self.skipping() { 0 } else { self.distinct_at.map(since).unwrap_or(0) };
            let spell = if self.engine == "rpgm" { None } else { hand_over(since(self.new_at), since_shot, self.ai_at.map(since).unwrap_or(u64::MAX), after) };
            if let Some(spell) = spell {
                // the quiet spell: since nothing new, or since the last new shot
                let anchor = match spell {
                    Spell::Quiet => self.new_at,
                    Spell::NoShot => self.distinct_at.unwrap_or(self.new_at),
                };
                // a plain Enter first, once per quiet spell: Jev's most common answer here
                // ("dialogue / game_scene: key Enter", 273 calls in Nov 16-20), and it moved
                // the game on 137 times
                // (judged by the next step: a new shot resets the quiet spell; an animated
                // screen that merely changes does not, so the AI is still asked then)
                if self.enter_tried != Some(anchor) {
                    self.enter_tried = Some(anchor);
                    self.tab.press(&tab::ENTER).await;
                    self.say("[tester] nothing new for a while: Enter first, the AI if that brings nothing");
                    continue;
                }
                if spell == Spell::NoShot {
                    self.ai_at = Some(now());
                    self.say(format!("[tester] no new shot for {since_shot}s though the screen moves: asking the AI"));
                }
                if let Some(h) = self.helper.clone() {
                    if h.unstuck(self).await {
                        self.new_at = now();
                        self.end_skip("the tester moved it on");
                        continue;
                    }
                }
            }
            if self.answer_choice().await? {
                continue;
            }
            if self.engine == "rpgm" && !self.rm_worth_shot(attempts).await {
                self.stall_check().await?;
                continue;
            }
            if self.snap().await? && self.same >= 2 && self.unstick().await? {
                self.same = 0;
            }
        }
        Ok(())
    }

    /// The whole run: load, past the menus, play until the budget or a stop.
    pub async fn run(&mut self, seconds: u64, keep: u32, shots: u32) -> Outcome {
        let t0 = now();
        self.deadline = t0 + Duration::from_secs(seconds);
        let reason = match self.run_inner(seconds, keep, shots).await {
            Ok(()) => "done".to_string(),
            Err(Stop(why)) => why,
        };
        let secs = t0.elapsed().as_secs();
        self.say(format!(
            "[play] ended ({reason}): {} new shots, {} frames, {} lines, {} skipped, {secs}s, screenshot {} ms avg",
            self.distinct,
            self.files,
            self.lines,
            self.skipped,
            self.tab.grab_mean_ms()
        ));
        let outcome = self.outcome.unwrap_or(match reason.as_str() {
            "ran out of time" => "out_of_time",
            "stopped" => "stopped",
            _ => "played",
        });
        let segments = std::mem::take(&mut self.seg_reports);
        Outcome { reason, seconds: secs, distinct: self.distinct, frames: self.files, lines: self.lines, engine: self.engine.clone(), outcome: outcome.to_string(), segments }
    }

    async fn run_inner(&mut self, seconds: u64, keep: u32, shots: u32) -> R<()> {
        // the engine is not there until the page has loaded
        let until = now() + Duration::from_secs(90);
        while !is_truthy(&self.eval("location.href !== 'about:blank' && document.readyState !== 'loading'").await) {
            self.check_stop()?;
            if now() > until {
                return stop("the game page did not load in 90 s");
            }
            ms(500).await;
        }
        self.refresh_view().await;
        self.engine = self.detect_engine().await;
        self.strip.set_engine(&self.engine);
        self.bridge = self.engine == "renpy";
        self.say(format!("[play] engine {}, {seconds}s, keep {keep}", self.engine));
        // the empty stop counts from here, as the logs it was measured on (page load excluded)
        self.started = now();
        self.wait_loaded(120.0).await?;
        self.refresh_view().await;
        self.guide_menus(true, 12).await?;
        let budget = if self.engine == "html" || self.engine == "rpgm" { shots * 2 } else { shots };
        if self.segments {
            self.play_segments(budget, keep).await
        } else {
            self.play(budget, keep).await
        }
    }
}

pub fn is_truthy(v: &Option<Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().map(|f| f != 0.0).unwrap_or(false),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

/// Python's repr() of what Ren'Py returned as a checkpoint identifier, for RENPY_CP_LOAD's %r.
fn py_repr(v: &Value) -> String {
    match v {
        Value::Null => "None".into(),
        Value::String(s) => serde_json::to_string(s).unwrap_or_default(),
        Value::Bool(b) => if *b { "True".into() } else { "False".into() },
        Value::Array(a) => format!("({}{})", a.iter().map(py_repr).collect::<Vec<_>>().join(", "), if a.len() == 1 { "," } else { "" }),
        other => other.to_string(),
    }
}

fn std_of(a: &[f32]) -> f32 {
    let m = a.iter().sum::<f32>() / a.len() as f32;
    (a.iter().map(|v| (v - m).powi(2)).sum::<f32>() / a.len() as f32).sqrt()
}

fn grey_of(rgb: &[f32]) -> Vec<f32> {
    rgb.chunks_exact(3).map(|p| (p[0] + p[1] + p[2]) / 3.0).collect()
}

/// What snap hid, to put back.
struct Hidden {
    clean: bool,
    key_h: bool,
    rpgm: bool,
    html: bool,
}

/// Ren'Py master-layer names ("bg park night", "eileen happy", "cg beach 2") to the
/// shot's tags: the background is the place, cg / event images are CGs, the rest are
/// people (their tag only: "eileen", not her expression).
pub fn shot_tags_renpy(names: &[String]) -> (Option<String>, Vec<String>, bool) {
    let (mut place, mut people, mut cg) = (None, Vec::new(), false);
    for n in names {
        let tag = n.split_whitespace().next().unwrap_or("").to_lowercase();
        // 3D VNs show whole pictures named by code ("a11_003", "u11_0004"): a picture
        // of the scene, not a character sprite
        let coded = tag.chars().any(|c| c.is_ascii_digit());
        if tag.starts_with("bg") || tag == "scene" || tag == "room" || tag == "location" {
            place = Some(n.to_lowercase());
        } else if coded || tag.starts_with("cg") || tag.starts_with("ev") || tag == "event" || tag == "scene_cg" {
            cg = true;
        } else if !tag.is_empty() && tag != "black" && tag != "white" && !people.contains(&tag) {
            people.push(tag);
        }
    }
    (place, people, cg)
}

#[cfg(test)]
mod tag_tests {
    #[test]
    fn empty_stop_only_with_no_shot_after_its_time() {
        assert!(!super::empty_stop(0, super::EMPTY_SECS - 1));
        assert!(super::empty_stop(0, super::EMPTY_SECS));
        assert!(!super::empty_stop(1, 600));
    }

    #[test]
    fn dry_stop_needs_enough_shots_and_a_dry_spell() {
        use super::dry_stop;
        assert!(!dry_stop(59, 600));
        assert!(!dry_stop(80, 89));
        assert!(dry_stop(60, 90));
    }

    use super::shot_tags_renpy;

    #[test]
    fn renpy_names_become_place_people_cg() {
        let n = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let (place, people, cg) = shot_tags_renpy(&n(&["bg park night", "eileen happy", "lucy sad", "eileen wink"]));
        assert_eq!(place.as_deref(), Some("bg park night"));
        assert_eq!(people, vec!["eileen", "lucy"]);
        assert!(!cg);
        let (place, people, cg) = shot_tags_renpy(&n(&["cg beach 2"]));
        assert_eq!((place, people.len(), cg), (None, 0, true));
        // coded picture names are scenes, not people
        let (_, people, cg) = shot_tags_renpy(&n(&["a11_003", "u11_0004"]));
        assert!(people.is_empty() && cg);
    }
}

/// Time added once at the deadline when a new shot came in the last EXTRA_IF_SHOT_WITHIN s.
const EXTRA_SECS: u64 = 240;
const EXTRA_IF_SHOT_WITHIN: u64 = 60;

/// Why the tester (Jev / Claude) is asked now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Spell {
    /// nothing new on screen for `after` s
    Quiet,
    /// no new shot for 2x `after` s though the screen keeps changing
    NoShot,
}

/// When the tester takes over. The screen check (`progressed`) counts a slightly moving
/// screen as new, so an animated canvas menu never went quiet: Cummy Bender (#3844) ran
/// 5 min on its menu with 0 AI calls while its NEW GAME button was drawn in the canvas.
/// So also when no new shot came for twice as long, at most once per `after` s on that
/// ground (its click may change the screen without a shot).
pub(crate) fn hand_over(since_new: u64, since_shot: u64, since_ai: u64, after: u64) -> Option<Spell> {
    if since_new > after {
        Some(Spell::Quiet)
    } else if since_shot > 2 * after && since_ai > after {
        Some(Spell::NoShot)
    } else {
        None
    }
}

#[cfg(test)]
mod hand_over_tests {
    use super::*;

    #[test]
    fn a_moving_screen_without_new_shots_still_reaches_the_ai() {
        assert_eq!(hand_over(5, 10, u64::MAX, 20), None, "fresh");
        assert_eq!(hand_over(25, 10, u64::MAX, 20), Some(Spell::Quiet));
        // the screen "changes" every step (since_new small) but no shot for 41 s
        assert_eq!(hand_over(2, 41, u64::MAX, 20), Some(Spell::NoShot));
        // asked 5 s ago on that ground: wait
        assert_eq!(hand_over(2, 60, 5, 20), None);
        assert_eq!(hand_over(2, 60, 21, 20), Some(Spell::NoShot));
    }
}
