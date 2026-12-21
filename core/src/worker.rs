//! The loop: N workers, each claiming the next game from the server's queue, playing
//! it in its own window (missing files repaired as the game asks), healing a weak
//! run, uploading the best shots and going on to the next game. No input.

use crate::ai::{self, Tester};
use crate::api::{Api, Claim, Game};
use crate::chrome::{raw, Browsers, Tab};
use crate::images::{self, ImageQueue};
use crate::js;
use crate::monitor::Monitor;
use crate::player::{Helper, Outcome, Progress, Session};
use crate::tab::GameTab;
use crate::Log;
use anyhow::Result;
use base64::Engine as _;
use serde::Serialize;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use crate::memory;
use tokio::sync::mpsc;

/// Minutes a game with its own art to fetch (art.rs) is played: for its health, its
/// repairs and a few shots of play; the art fills the gallery.
const ART_PLAY_MINUTES: u64 = 3;
/// The most such a game is played in all, its replays (heal rounds) included.
const ART_PLAY_MAX_SECS: u64 = 5 * 60;
/// Images to fetch that make a gallery without play: fewer, and the game is played as
/// long as any other.
const ART_PLENTY: usize = 30;

/// Games whose images are fetched at once ("Images only"), beside the ones playing: no
/// Chrome, mostly downloads.
const IMAGE_LANES: usize = 2;
/// The image lanes' slot numbers, apart from the playing workers' (the window shows them
/// as "images").
pub const IMAGE_SLOT: usize = 1000;

#[derive(Debug, Clone, Serialize)]
pub struct Settings {
    pub minutes: u64,
    pub keep: u32,
    /// fewer kept than this and repairs happened: replay (screens.py SCREENS_MIN_KEPT)
    pub min_kept: u32,
    pub heal_rounds: u32,
    /// None: automatic (1..=max_workers by frame rate and screenshot time)
    pub workers: Option<usize>,
    pub max_workers: usize,
    /// the most memory the games may take together (their Chromes and the app), GB;
    /// None: this computer's memory less 5 GB (memory::auto_limit)
    pub memory_limit_gb: Option<f64>,
    pub show: bool,
    pub machine: String,
    /// Jev / Claude when the rules are stuck (through the server; capped there)
    pub jev: bool,
    pub claude: bool,
    pub doctor: bool,
    pub namer: bool,
    /// choose the gallery with the local vision models and Claude (spec/screens-jev-rules.md
    /// sections G-J); off, or before the models are downloaded: the score-only pick
    pub curate: bool,
    /// keep the computer from idle sleep while games play (awake.rs)
    pub keep_awake: bool,
    /// play in segments: the opening, then 3 later parts (player/segments.rs)
    pub segments: bool,
    /// a Ren'Py web build's own full-screen art fetched after a shorter play
    /// (ART_PLAY_MINUTES) and chosen from with the run's shots (art.rs)
    pub art_first: bool,
    /// worker slots per Chrome (chrome::Browsers); None: Browsers::default_per_chrome (2)
    pub games_per_chrome: Option<usize>,
    /// this machine's own Jev / Anthropic keys (keychain): direct calls when set
    #[serde(skip)]
    pub ai_keys: crate::ai_client::Keys,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            minutes: 5,
            keep: 15,
            min_kept: 5,
            heal_rounds: 2,
            workers: None,
            // ~3 GB a game: 6 on an 18 GB Mac (8 filled its swap, measured), more on bigger ones
            max_workers: ((crate::memory::total_memory() >> 30) / 3).clamp(2, 10) as usize,
            memory_limit_gb: None,
            show: false,
            machine: hostname(),
            jev: true,
            claude: true,
            doctor: true,
            namer: true,
            curate: true,
            keep_awake: true,
            segments: true,
            art_first: true,
            games_per_chrome: None,
            ai_keys: Default::default(),
        }
    }
}

fn hostname() -> String {
    std::env::var("HOSTNAME")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .ok()
        .or_else(|| std::process::Command::new("hostname").output().ok().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()))
        .unwrap_or_else(|| "screens-app".into())
}

/// The game cannot be played as it is (its page is a 404, an error page): a result,
/// not a failure of the app. The queue does not retry it.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct Broken(pub String);

/// The run was already reported (its Finished event and the server's run record, with
/// the whole log): the error is only for the queue. Without it the failure path reported
/// it again and overwrote the run's log on the server with one line.
#[derive(Debug, Clone)]
pub struct Reported(pub String);

impl std::fmt::Display for Reported {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// What the UI hears from the workers.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    Phase { slot: usize, game_id: Option<u64>, game: Option<String>, phase: String },
    Log { slot: usize, line: String },
    Progress { slot: usize, game_id: u64, progress: Progress, restored: u32, ai_calls: u32 },
    Frame { slot: usize, game_id: u64, jpeg_b64: String },
    /// a shot kept as new during the run (`n`: its number in the run's strip)
    Shot { slot: usize, game_id: u64, n: usize, score: f32, jpeg_b64: String },
    Finished { slot: usize, game_id: u64, game: String, kept: u32, uploaded: u32, kept_existing: bool, reason: String, outcome: String, summary: Value },
    Workers { active: usize, target: usize },
    /// what the games take now and the limit, GB
    Memory { used_gb: f64, limit_gb: f64 },
    /// the local vision models' download (done == total: ready); error when it failed
    Models { done: u64, total: u64, error: Option<String> },
    Idle { slot: usize },
}

pub type Events = mpsc::UnboundedSender<Event>;

pub struct Runner {
    pub api: Api,
    /// one Chrome per worker slot (see Browsers)
    pub browsers: Arc<Browsers>,
    pub settings: Arc<Mutex<Settings>>,
    pub events: Events,
    pub stop: Arc<AtomicBool>,
    pub paused: Arc<AtomicBool>,
    pub helper: Option<Arc<dyn Helper>>,
    /// Games to play next on this machine ("Play now"), before the queue.
    pub local: Arc<Mutex<Vec<u64>>>,
    /// off: only the images queue runs, no game is played (and it stops when that is empty)
    pub play: Arc<AtomicBool>,
    /// the "Images only" queue (images.rs); None: the CLI has none
    pub images: Option<Arc<ImageQueue>>,
    /// games whose images are being fetched now: a play of one waits for it
    imaging: Arc<Mutex<std::collections::HashSet<u64>>>,
    vision_asked: Arc<AtomicBool>,
    target: Arc<AtomicUsize>,
    /// what the games take now (bytes), and the limit, for the tuner
    mem_used: Arc<std::sync::atomic::AtomicU64>,
    mem_limit: Arc<std::sync::atomic::AtomicU64>,
    /// the local vision models once downloaded and loaded (None inside: they failed)
    vision: Arc<std::sync::OnceLock<Option<Arc<crate::vision::Vision>>>>,
    /// games playing now, with their slot: one game is never played by two workers
    playing: Arc<Mutex<std::collections::HashMap<u64, usize>>>,
    /// per slot: set to end the game's play now and keep what it has (memory guard)
    finish: Arc<Mutex<std::collections::HashMap<usize, Finish>>>,
    /// per slot with a game: its phase, when it last logged or made progress, its queue item
    slot_state: Arc<Mutex<std::collections::HashMap<usize, SlotState>>>,
    /// no idle sleep while games play
    awake: Arc<crate::awake::Awake>,
}

struct SlotState {
    phase: String,
    active: std::time::Instant,
    item_id: u64,
}

/// A slot with no log line and no progress this long is stuck: its game is asked to
/// finish, and its Chrome ended 90 s later if it is still in it (slots once stayed
/// silent for hours until the app was restarted).
const SILENT_SECS: u64 = 600;
const FINISH_GRACE_SECS: u64 = 90;
/// Phases that run in the game's Chrome (ending it then loses only the play)
const CHROME_PHASES: [&str; 6] = ["starting run", "opening window", "preparing", "loading game", "playing", "healing"];

/// A slot's "finish now" flag and when the memory guard raised it.
#[derive(Clone, Default)]
struct Finish {
    flag: Arc<AtomicBool>,
    asked: Option<std::time::Instant>,
}

impl Runner {
    pub fn new(api: Api, browsers: Browsers, settings: Settings, events: Events) -> Arc<Self> {
        // automatic: start at 2 (4 at once measured as good as one alone), then one more
        // a minute while there is room (tune)
        let start = settings.workers.unwrap_or(2.min(settings.max_workers)).max(1);
        Arc::new(Runner {
            api,
            browsers: Arc::new(browsers),
            settings: Arc::new(Mutex::new(settings)),
            events,
            stop: Arc::default(),
            paused: Arc::default(),
            helper: None,
            local: Arc::default(),
            play: Arc::new(AtomicBool::new(true)),
            images: None,
            imaging: Arc::default(),
            vision_asked: Arc::default(),
            target: Arc::new(AtomicUsize::new(start)),
            mem_used: Arc::default(),
            mem_limit: Arc::default(),
            vision: Arc::default(),
            playing: Arc::default(),
            finish: Arc::default(),
            slot_state: Arc::default(),
            awake: Arc::default(),
        })
    }

    pub fn with_helper(self: Arc<Self>, helper: Arc<dyn Helper>) -> Arc<Self> {
        let mut r = Arc::try_unwrap(self).ok().expect("with_helper before run");
        r.helper = Some(helper);
        Arc::new(r)
    }

    /// With the "Images only" queue; `play` off: nothing else.
    pub fn with_images(self: Arc<Self>, images: Arc<ImageQueue>, play: bool) -> Arc<Self> {
        let mut r = Arc::try_unwrap(self).ok().expect("with_images before run");
        r.images = Some(images);
        r.play = Arc::new(AtomicBool::new(play));
        Arc::new(r)
    }

    /// Run until stopped: worker slots come and go as the target count changes.
    pub async fn run(self: Arc<Self>) {
        clean_old_runs(self.browsers.data_dir());
        if self.settings.lock().unwrap().curate {
            self.ask_vision();
        }
        let lanes: Vec<_> = self.images.iter().flat_map(|q| (0..IMAGE_LANES).map(|n| tokio::spawn(self.clone().image_lane(IMAGE_SLOT + n, q.clone())))).collect();
        let mut slots: Vec<Option<tokio::task::JoinHandle<()>>> = Vec::new();
        let tuner = tokio::spawn(self.clone().tune());
        let guard = tokio::spawn(self.clone().guard_memory());
        let watch = tokio::spawn(self.clone().watch_slots());
        while !self.stop.load(Ordering::Relaxed) {
            let playing = self.play.load(Ordering::Relaxed);
            if let Some(q) = self.images.as_ref().filter(|_| !playing) {
                q.stop_if_idle(&self.play, &self.stop);
            }
            let target = if playing { self.target.load(Ordering::Relaxed) } else { 0 };
            for slot in 0..target {
                if slots.len() <= slot {
                    slots.push(None);
                }
                if slots[slot].as_ref().map(|h| h.is_finished()).unwrap_or(true) {
                    let me = self.clone();
                    slots[slot] = Some(tokio::spawn(async move { me.worker(slot).await }));
                }
            }
            let _ = self.events.send(Event::Workers { active: slots.iter().filter(|s| s.as_ref().map(|h| !h.is_finished()).unwrap_or(false)).count(), target });
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        tuner.abort();
        guard.abort();
        watch.abort();
        self.awake.set(false);
        for h in slots.into_iter().flatten().chain(lanes) {
            let _ = h.await;
        }
    }

    /// The automatic worker count: one more while every game still draws >= 20 fps
    /// and screenshots stay under 2 s; one fewer when either is missed.
    /// The memory limit, every 10 s: over it, one game fewer (the slot ends after its
    /// game; at most one step every 30 s). A game over its share of the limit
    /// (`game_cap`) is asked to finish now: its play ends and the shots it has are
    /// chosen and uploaded as usual (a kill threw a whole run away: 4 a day, one at
    /// 5.3 GB). 20% over the limit, the heaviest game is asked to finish too, and only
    /// if it is still there a minute later is its Chrome ended and the game queued again.
    /// The tuner adds no game while the games take over 80% of the limit.
    async fn guard_memory(self: Arc<Self>) {
        let machine = memory::total_memory();
        let mut last_cut = std::time::Instant::now() - Duration::from_secs(60);
        loop {
            tokio::time::sleep(Duration::from_secs(10)).await;
            let limit_gb = self.settings.lock().unwrap().memory_limit_gb;
            let limit = limit_gb.map(|g| (g * (1u64 << 30) as f64) as u64).unwrap_or_else(|| memory::auto_limit(machine)).max(2 << 30);
            let chromes = self.browsers.shares().await;
            let slots = tokio::task::spawn_blocking(move || memory::per_slot(&chromes)).await.unwrap_or_default();
            let used = slots.iter().map(|(_, b)| *b).sum::<u64>() + memory::footprint(std::process::id());
            self.mem_used.store(used, Ordering::Relaxed);
            self.mem_limit.store(limit, Ordering::Relaxed);
            let _ = self.events.send(Event::Memory { used_gb: memory::gb(used), limit_gb: memory::gb(limit) });
            if !self.play.load(Ordering::Relaxed) {
                continue; // images only: no game to take away
            }
            let facts = format!("games take {:.1} GB, limit {:.1} GB", memory::gb(used), memory::gb(limit));
            let cap = game_cap(limit, self.target.load(Ordering::Relaxed));
            // a Chrome no slot uses (usize::MAX) counts in `used`, has no game to finish
            for &(slot, bytes) in slots.iter().filter(|(s, _)| *s != usize::MAX) {
                if bytes > cap && self.ask_finish(slot) {
                    let _ = self.events.send(Event::Log {
                        slot,
                        line: format!("[memory] finishing this game now ({:.1} GB, over its {:.1} GB share; {facts}): the shots it has are kept", memory::gb(bytes), memory::gb(cap)),
                    });
                }
            }
            if used <= limit || last_cut.elapsed() < Duration::from_secs(30) {
                continue;
            }
            last_cut = std::time::Instant::now();
            let cur = self.target.load(Ordering::Relaxed);
            let next = cur.saturating_sub(1).max(1);
            if next != cur {
                self.target.store(next, Ordering::Relaxed);
                let _ = self.events.send(Event::Log { slot: 0, line: format!("[memory] {cur} -> {next} games at once: {facts}") });
            }
            if used > limit + limit / 5 && slots.len() > 1 {
                if let Some(&(slot, bytes)) = slots.iter().filter(|(s, _)| *s != usize::MAX).max_by_key(|(_, b)| *b) {
                    let asked = self.finish.lock().unwrap().get(&slot).and_then(|f| f.asked);
                    match asked {
                        Some(t) if t.elapsed() >= Duration::from_secs(60) => {
                            let _ = self.events.send(Event::Log {
                                slot,
                                line: format!("[memory] stopping this game now ({:.1} GB; {facts}): it did not finish in a minute, it goes back to the queue", memory::gb(bytes)),
                            });
                            self.browsers.kill_slot(slot).await;
                        }
                        Some(_) => {}
                        None => {
                            if self.ask_finish(slot) {
                                let _ = self.events.send(Event::Log {
                                    slot,
                                    line: format!("[memory] finishing this game now ({:.1} GB, the heaviest; {facts}): the shots it has are kept", memory::gb(bytes)),
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    /// Asks the game in `slot` to finish now. False if it was asked already.
    fn ask_finish(&self, slot: usize) -> bool {
        let mut m = self.finish.lock().unwrap();
        let f = m.entry(slot).or_default();
        if f.asked.is_some() {
            return false;
        }
        f.asked = Some(std::time::Instant::now());
        f.flag.store(true, Ordering::Relaxed);
        true
    }

    /// A new game in `slot`: a fresh "finish now" flag for its sessions.
    fn finish_flag(&self, slot: usize) -> Arc<AtomicBool> {
        let f = Finish::default();
        let flag = f.flag.clone();
        self.finish.lock().unwrap().insert(slot, f);
        flag
    }

    /// Download (once, ~650 MB) and load the local vision models in the background; the
    /// games played meanwhile use the score-only pick.
    async fn load_vision(self: Arc<Self>) {
        let data = self.browsers.data_dir().to_path_buf();
        let ev = self.events.clone();
        let last = Arc::new(Mutex::new(std::time::Instant::now() - Duration::from_secs(5)));
        let dir = crate::vision::ensure_models(&data, move |done, total| {
            let mut l = last.lock().unwrap();
            if done == total || l.elapsed() > Duration::from_millis(500) {
                *l = std::time::Instant::now();
                let _ = ev.send(Event::Models { done, total, error: None });
            }
        })
        .await;
        let loaded = match dir {
            Ok(d) => tokio::task::spawn_blocking(move || crate::vision::Vision::load(&d)).await.map_err(|e| anyhow::anyhow!("{e}")).and_then(|r| r),
            Err(e) => Err(e),
        };
        match loaded {
            Ok(v) => {
                let _ = self.vision.set(Some(Arc::new(v)));
                let _ = self.events.send(Event::Log { slot: 0, line: "[vision] local models ready: galleries are chosen with them from now on".into() });
            }
            Err(e) => {
                let _ = self.vision.set(None);
                let _ = self.events.send(Event::Models { done: 0, total: 0, error: Some(format!("{e:#}")) });
                let _ = self.events.send(Event::Log { slot: 0, line: format!("[vision] models not available ({e:#}): score-only pick") });
            }
        }
    }

    async fn tune(self: Arc<Self>) {
        let mut last_reason = String::new();
        // a drop needs the bad sign twice in a row, and after any drop (here or by the
        // memory guard) no game is added for 2 min: the count flipped 1 <-> 2 about 50
        // times a day (Nov 17-19) and sat at 1 most of the time
        let mut bad_streak = 0u32;
        let mut last_set = self.target.load(Ordering::Relaxed);
        let mut last_drop = std::time::Instant::now() - Duration::from_secs(600);
        loop {
            tokio::time::sleep(Duration::from_secs(60)).await;
            if !self.play.load(Ordering::Relaxed) {
                continue;
            }
            let (fixed, max) = {
                let s = self.settings.lock().unwrap();
                (s.workers, s.max_workers)
            };
            if let Some(n) = fixed {
                // a fixed count too, but never back up past a memory cut while the
                // games still take over 80% of the limit
                let cur = self.target.load(Ordering::Relaxed);
                let tight = self.mem_used.load(Ordering::Relaxed) > self.mem_limit.load(Ordering::Relaxed) / 10 * 8;
                if !(n > cur && tight) {
                    self.target.store(n.max(1), Ordering::Relaxed);
                }
                continue;
            }
            // since the last check: the slowest game's frame rate (None: no game reports
            // its frames, as many Ren'Py and HTML games do: not a reason to wait) and the
            // slowest screenshot time
            let h = std::mem::take(&mut *HEALTH.lock().unwrap());
            let worst_fps = worst_median(&h.fps);
            // memory is the ceiling (each game's Chrome holds 1-2 GB): on an 18 GB M3 Pro,
            // 8 games at once filled the swap and the heaviest game slowed; 6 held
            let free = free_memory_share();
            let cur = self.target.load(Ordering::Relaxed);
            if cur < last_set {
                last_drop = std::time::Instant::now();
            }
            let fps_ok = worst_fps.map(|f| f >= 20.0).unwrap_or(true);
            let fps_bad = worst_fps.map(|f| f < 12.0).unwrap_or(false);
            // free memory is the whole machine's (other apps take it too): a safety net
            // only; what the games take against the limit (the memory guard) leads
            let bad = fps_bad || h.grab_ms > 3000 || free < 0.05;
            bad_streak = if bad { bad_streak + 1 } else { 0 };
            let (next, reason) = if bad && bad_streak >= 2 {
                bad_streak = 0;
                (cur.saturating_sub(1).max(1), "games slowing down or memory short")
            } else if bad {
                (cur, "games slowing down or memory short (once: checking again)")
            } else if last_drop.elapsed() < Duration::from_secs(120) {
                (cur, "a game was taken away under 2 min ago")
            } else if !fps_ok {
                (cur, "the slowest game is under 20 fps")
            } else if h.grab_ms >= 2000 {
                (cur, "screenshots take 2 s or more")
            } else if free < 0.12 {
                (cur, "under 12% of memory free")
            } else if self.mem_used.load(Ordering::Relaxed) > self.mem_limit.load(Ordering::Relaxed) / 10 * 8 {
                (cur, "the games take over 80% of the memory limit")
            } else if cur >= max {
                (cur, "at the maximum")
            } else {
                (cur + 1, "room for one more")
            };
            let facts = format!(
                "slowest game {}, screenshots {} ms, {:.0}% memory free",
                worst_fps.map(|f| format!("{f:.0} fps")).unwrap_or_else(|| "fps not reported".into()),
                h.grab_ms,
                free * 100.0
            );
            if next != cur {
                let _ = self.events.send(Event::Log { slot: 0, line: format!("[workers] {cur} -> {next}: {reason} ({facts})") });
                self.target.store(next, Ordering::Relaxed);
                last_reason.clear();
            } else if reason != last_reason {
                let _ = self.events.send(Event::Log { slot: 0, line: format!("[workers] staying at {cur}: {reason} ({facts})") });
                last_reason = reason.to_string();
            }
            last_set = next;
            if next < cur {
                last_drop = std::time::Instant::now();
            }
        }
    }

    fn log_for(&self, slot: usize) -> Log {
        let tx = self.events.clone();
        let st = self.slot_state.clone();
        Arc::new(move |line: String| {
            tracing::info!("[w{slot}] {line}");
            if let Some(s) = st.lock().unwrap().get_mut(&slot) {
                s.active = std::time::Instant::now();
            }
            let _ = tx.send(Event::Log { slot, line });
        })
    }

    fn set_phase(&self, slot: usize, phase: &str) {
        if let Some(s) = self.slot_state.lock().unwrap().get_mut(&slot) {
            s.phase = phase.to_string();
            s.active = std::time::Instant::now();
        }
    }

    /// Every 5 s: holds the computer awake while games play; after a sleep, gets the
    /// games out of the Chromes that slept (each finishes with its shots, or goes back
    /// to the queue if another worker took it meanwhile); and ends silent slots.
    async fn watch_slots(self: Arc<Self>) {
        let mut sleep = crate::awake::SleepWatch::new();
        let mut idle_since: Option<std::time::Instant> = None;
        loop {
            tokio::time::sleep(Duration::from_secs(5)).await;
            let busy = !self.slot_state.lock().unwrap().is_empty() || !self.imaging.lock().unwrap().is_empty();
            // between two games a slot has none for a moment: let go only after 2 min idle
            idle_since = if busy { None } else { idle_since.or(Some(std::time::Instant::now())) };
            let keep = self.settings.lock().unwrap().keep_awake;
            let want = keep && !self.paused.load(Ordering::Relaxed) && !self.stop.load(Ordering::Relaxed)
                && idle_since.map(|t| t.elapsed() < Duration::from_secs(120)).unwrap_or(true);
            if want != self.awake.held() {
                self.awake.set(want);
                let line = if want { "[awake] keeping this computer from sleeping while games play" } else { "[awake] sleep allowed again (no game playing)" };
                let _ = self.events.send(Event::Log { slot: 0, line: line.into() });
            }
            if let Some(slept) = sleep.check() {
                self.after_sleep(slept).await;
                continue;
            }
            // silent slots, and games asked to finish that did not
            let now = std::time::Instant::now();
            let states: Vec<(usize, String, std::time::Instant)> =
                self.slot_state.lock().unwrap().iter().map(|(k, v)| (*k, v.phase.clone(), v.active)).collect();
            for (slot, phase, active) in states {
                let silent = now.duration_since(active).as_secs();
                if silent >= SILENT_SECS && self.ask_finish(slot) {
                    let _ = self.events.send(Event::Log { slot, line: format!("[watch] nothing from this worker for {} min ({phase}): finishing its game", silent / 60) });
                }
                self.end_if_not_finished(slot, &phase).await;
            }
        }
    }

    /// A game asked to finish that is still in its Chrome FINISH_GRACE_SECS later: its
    /// Chrome is ended (the game goes back to the queue).
    async fn end_if_not_finished(&self, slot: usize, phase: &str) {
        let asked = self.finish.lock().unwrap().get(&slot).and_then(|f| f.asked);
        if asked.is_some_and(|t| t.elapsed() >= Duration::from_secs(FINISH_GRACE_SECS)) && CHROME_PHASES.contains(&phase) {
            let _ = self.events.send(Event::Log { slot, line: format!("[watch] the game did not finish in {FINISH_GRACE_SECS} s ({phase}): its Chrome is ended, the game goes back to the queue") });
            self.browsers.kill_slot(slot).await;
        }
    }

    async fn after_sleep(&self, slept: Duration) {
        let mins = slept.as_secs() / 60;
        let _ = self.events.send(Event::Log { slot: 0, line: format!("[sleep] this computer slept {mins} min: the games playing are finished or queued again") });
        // the network comes back a little after the wake
        let t0 = std::time::Instant::now();
        while self.api.me().await.is_err() {
            if t0.elapsed() > Duration::from_secs(120) {
                let _ = self.events.send(Event::Log { slot: 0, line: "[sleep] the server did not answer in 2 min after the wake: going on".into() });
                break;
            }
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
        let items: Vec<(usize, u64)> = self.slot_state.lock().unwrap().iter().map(|(k, v)| (*k, v.item_id)).collect();
        for (slot, item) in items {
            // a claim older than claim_minutes went back to the queue while we slept:
            // another worker may have the game now
            if item > 0 && self.api.touch(item).await.is_err() {
                let _ = self.events.send(Event::Log { slot, line: "[sleep] this game's claim lapsed while asleep: it is ended here".into() });
                self.ask_finish(slot);
                self.browsers.kill_slot(slot).await;
                continue;
            }
            if self.ask_finish(slot) {
                let _ = self.events.send(Event::Log { slot, line: "[sleep] finishing this game now with the shots it has (its Chrome slept)".into() });
            }
        }
    }

    async fn worker(self: Arc<Self>, slot: usize) {
        let log = self.log_for(slot);
        let mut played = 0u32;
        while !self.stop.load(Ordering::Relaxed) {
            if slot >= self.target.load(Ordering::Relaxed) {
                break; // the tuner took this slot away: finish here
            }
            if self.paused.load(Ordering::Relaxed) {
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            }
            let claim = match self.next_game(slot).await {
                Ok(Some(c)) => c,
                Ok(None) => {
                    let _ = self.events.send(Event::Idle { slot });
                    tokio::time::sleep(Duration::from_secs(60)).await;
                    continue;
                }
                Err(e) => {
                    log(format!("could not get a game: {e}"));
                    tokio::time::sleep(Duration::from_secs(30)).await;
                    continue;
                }
            };
            let game_id = claim.game.id;
            // the claim stays ours while the game plays, however long (it expires on the
            // server after 30 min without a word; runs took up to 79 min)
            let heartbeat = (claim.item_id > 0).then(|| {
                let api = self.api.clone();
                let item = claim.item_id;
                tokio::spawn(async move {
                    loop {
                        tokio::time::sleep(Duration::from_secs(300)).await;
                        let _ = api.touch(item).await;
                    }
                })
            });
            // its images are being fetched right now: two runs never write one gallery at
            // once (the claim is ours meanwhile; the lane never takes a game in `playing`)
            if self.imaging.lock().unwrap().contains(&game_id) {
                log(format!("game {game_id}: its images are being fetched, playing it after that"));
                while self.imaging.lock().unwrap().contains(&game_id) {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
            }
            self.slot_state.lock().unwrap().insert(slot, SlotState { phase: "starting run".into(), active: std::time::Instant::now(), item_id: claim.item_id });
            let result = self.play_claim(slot, &claim, &log).await;
            self.slot_state.lock().unwrap().remove(&slot);
            if let Some(h) = heartbeat {
                h.abort();
            }
            self.playing.lock().unwrap().remove(&game_id);
            if let (Ok(()), Some(q)) = (&result, &self.images) {
                q.full_run_done(game_id);
            }
            // a fresh Chrome every few games: one Chrome that played many games
            // holds on to memory (GPU, caches, renderer heaps) long after their tabs
            played += 1;
            if played % CHROME_GAMES == 0 {
                self.browsers.close_slot(slot).await;
            }
            if claim.item_id > 0 {
                let (ok, err, fatal) = match &result {
                    Ok(_) => (true, None, false),
                    Err(e) => (false, Some(e.to_string()), e.downcast_ref::<Broken>().is_some()),
                };
                if let Err(e) = self.api.done(claim.item_id, ok, err.as_deref(), fatal).await {
                    log(format!("queue: {e}"));
                }
            }
            if let Err(e) = result {
                log(format!("game {game_id} failed: {e:#}"));
            }
        }
        // this slot's Chrome goes with it (the tuner took the slot, or Stop)
        self.browsers.close_slot(slot).await;
        let _ = self.events.send(Event::Phase { slot, game_id: None, game: None, phase: "stopped".into() });
    }

    /// "Play now" games first (not through the queue), else the queue. A game another
    /// worker is playing now is not taken again (Play now pressed twice, or for a game the
    /// queue handed out): a queue item for it is closed, the run playing it makes the gallery.
    async fn next_game(&self, slot: usize) -> Result<Option<Claim>> {
        loop {
            let local = self.local.lock().unwrap().pop();
            let Some(id) = local else { break };
            if let Some(other) = self.take(id, slot) {
                self.log_for(slot)(format!("game {id} skipped: worker {} plays it now", other + 1));
                continue;
            }
            // claimed on the server: another machine's worker never gets it meanwhile
            let machine = self.settings.lock().unwrap().machine.clone();
            return match self.api.claim_game(id, &machine).await {
                Ok(Some(c)) => Ok(Some(c)),
                Ok(None) => {
                    self.playing.lock().unwrap().remove(&id);
                    self.log_for(slot)(format!("game {id} skipped: a worker on another computer plays it now"));
                    continue;
                }
                Err(e) => {
                    self.playing.lock().unwrap().remove(&id);
                    Err(e)
                }
            };
        }
        let machine = self.settings.lock().unwrap().machine.clone();
        loop {
            let Some(claim) = self.api.claim(&machine).await? else { return Ok(None) };
            let Some(other) = self.take(claim.game.id, slot) else { return Ok(Some(claim)) };
            self.log_for(slot)(format!("game {} skipped: worker {} plays it now", claim.game.id, other + 1));
            self.api.done(claim.item_id, true, None, false).await?;
        }
    }

    /// Marks a game as playing in `slot`; Some(other slot) when one plays it already.
    fn take(&self, game_id: u64, slot: usize) -> Option<usize> {
        let mut playing = self.playing.lock().unwrap();
        if let Some(&other) = playing.get(&game_id) {
            return Some(other);
        }
        playing.insert(game_id, slot);
        None
    }

    async fn play_claim(&self, slot: usize, claim: &Claim, log: &Log) -> Result<()> {
        let game = claim.game.clone();
        let settings = self.settings.lock().unwrap().clone();
        let phase = |p: &str| {
            self.set_phase(slot, p);
            let _ = self.events.send(Event::Phase { slot, game_id: Some(game.id), game: Some(game.name.clone()), phase: p.into() });
        };
        phase("starting run");
        log(format!("== {} (#{}, attempt {})", game.name, game.id, claim.attempt));
        if claim.allow_approved && game.approved {
            log("an approved game picked by hand: its gallery is replaced only by a better run".into());
        }
        let Some(url) = game.play_url.clone() else { anyhow::bail!("the game has no URL to play") };
        // only games nobody has approved yet: the server refuses the rest (409)
        if let Some(why) = &game.not_playable {
            log(format!("not played: {why}"));
            return Err(Broken(format!("not played: {why}")).into());
        }
        let run_id = match step("starting the run on the server", 30, self.api.start_run(game.id, claim.allow_approved)).await {
            Ok(id) => id,
            Err(e) if e.to_string().contains("HTTP 409") => {
                let why = format!("{e:#}");
                let why = why.rsplit("409 Conflict: ").next().unwrap_or(&why).to_string();
                let _ = self.events.send(Event::Phase { slot, game_id: Some(game.id), game: Some(game.name.clone()), phase: format!("failed: {why}") });
                log(why.clone());
                return Err(Broken(why).into());
            }
            Err(e) => return Err(e),
        };
        let result = self.play_run(slot, claim, run_id, &url, log).await;
        // the run's full-size shots are uploaded (or not wanted): gone, whatever happened
        let _ = std::fs::remove_dir_all(run_dir(self.browsers.data_dir(), run_id));
        match result {
            Ok(()) => Ok(()),
            Err(e) if e.downcast_ref::<Reported>().is_some() => {
                let why = e.to_string();
                let _ = self.events.send(Event::Phase { slot, game_id: Some(game.id), game: Some(game.name.clone()), phase: format!("failed: {why}") });
                Err(e)
            }
            Err(e) => {
                let why = format!("{e:#}");
                let _ = self.events.send(Event::Phase { slot, game_id: Some(game.id), game: Some(game.name.clone()), phase: format!("failed: {why}") });
                log(format!("failed: {why}"));
                let broken = e.downcast_ref::<Broken>().is_some();
                let outcome = if broken { "broken_load" } else { "error" };
                let summary = json!({ "url": url, "why": why });
                let _ = self.api.update_run(run_id, json!({ "status": "failed", "log": format!("failed: {why}"), "machine": settings.machine, "outcome": outcome, "summary": summary })).await;
                let _ = self.events.send(Event::Finished {
                    slot, game_id: game.id, game: game.name.clone(), kept: 0, uploaded: 0, kept_existing: false,
                    reason: why.clone(), outcome: outcome.into(), summary,
                });
                Err(e)
            }
        }
    }

    /// The picks to the gallery in order; the first says how many come and whether they
    /// replace the old gallery. (uploaded, the server kept the old gallery)
    async fn upload_picks(&self, game: &Game, run_id: u64, picked: &[(Vec<u8>, Option<String>)], better: bool, allow_approved: bool, tee: &Log) -> (u32, bool) {
        let total = picked.len();
        let (mut uploaded, mut kept_existing) = (0u32, false);
        for (i, k) in picked.iter().enumerate() {
            if self.stop.load(Ordering::Relaxed) && i == 0 {
                break;
            }
            // a failed shot is sent once more after a pause (Nov 19: a stalled Bunny write
            // lost shots 1-4 of 3708; shot 5 went through 23 s later). The server dedupes
            // on the run's file names, so a first try that landed after all is not doubled.
            let mut sent = self.api.upload_shot(game.id, run_id, k.0.clone(), k.1.as_deref(), i, (i == 0).then_some(total), better, allow_approved).await;
            if let Err(e) = &sent {
                tee(format!("Upload {}: {e}; trying once more in 10 s", i + 1));
                tokio::time::sleep(Duration::from_secs(10)).await;
                sent = self.api.upload_shot(game.id, run_id, k.0.clone(), k.1.as_deref(), i, (i == 0).then_some(total), better, allow_approved).await;
            }
            match sent {
                Ok(v) if v["kept_existing"].as_bool() == Some(true) => {
                    kept_existing = true;
                    tee(format!("Upload: the gallery's {} captured shots beat this run's {total}: kept them", game.captured));
                    break;
                }
                Ok(v) => uploaded += v["added"].as_u64().unwrap_or(0) as u32,
                Err(e) => tee(format!("Upload {}: {e}", i + 1)),
            }
        }
        (uploaded, kept_existing)
    }

    /// Loads the local vision models in the background, once.
    fn ask_vision(self: &Arc<Self>) {
        if !self.vision_asked.swap(true, Ordering::Relaxed) {
            tokio::spawn(self.clone().load_vision());
        }
    }

    /// Works through the "Images only" queue, beside the workers that play.
    async fn image_lane(self: Arc<Self>, slot: usize, queue: Arc<ImageQueue>) {
        let log = self.log_for(slot);
        let mut told = false;
        while !self.stop.load(Ordering::Relaxed) {
            if self.paused.load(Ordering::Relaxed) || !queue.has_waiting() {
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            }
            // always chosen with the local models, whatever the setting for played games
            self.ask_vision();
            let Some(vision) = self.vision.get().cloned() else {
                if !told {
                    told = true;
                    log("[images] waiting for the local vision models".into());
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            };
            let item = {
                // under `playing`'s lock: a worker marks its game there before it looks at `imaging`
                let playing = self.playing.lock().unwrap();
                let item = queue.take(|id| !playing.contains_key(&id));
                if let Some(i) = &item {
                    self.imaging.lock().unwrap().insert(i.id);
                }
                item
            };
            let Some(item) = item else {
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            };
            let (status, note, shots) = match vision {
                Some(v) => self.images_run(slot, &item, &v, &log).await,
                None => (images::Status::Failed, "the local vision models are not available (see the log); Start again to retry them".into(), 0),
            };
            log(format!("[images] {} (#{}): {note}", item.name, item.id));
            queue.finish(item.id, status, note, shots);
            self.imaging.lock().unwrap().remove(&item.id);
            let _ = self.events.send(Event::Phase { slot, game_id: None, game: None, phase: "stopped".into() });
        }
    }

    /// One game's own art fetched, chosen and uploaded, with no play: how it ended, for
    /// the images queue. A game with no image list leaves no run on the server.
    async fn images_run(&self, slot: usize, item: &images::Item, vision: &Arc<crate::vision::Vision>, log: &Log) -> (images::Status, String, u32) {
        use images::Status;
        let phase = |p: &str| {
            let _ = self.events.send(Event::Phase { slot, game_id: Some(item.id), game: Some(item.name.clone()), phase: p.into() });
        };
        let finished = |kept: usize, uploaded: u32, kept_existing: bool, reason: &str, outcome: &str, summary: Value| {
            let _ = self.events.send(Event::Finished {
                slot, game_id: item.id, game: item.name.clone(), kept: kept as u32, uploaded, kept_existing,
                reason: reason.into(), outcome: outcome.into(), summary,
            });
        };
        phase("fetching art");
        let run_log: Arc<Mutex<Vec<String>>> = Arc::default();
        let tee: Log = {
            let (log, lines) = (log.clone(), run_log.clone());
            Arc::new(move |line: String| {
                lines.lock().unwrap().push(line.clone());
                log(line);
            })
        };
        tee(format!("== {} (#{}): images only", item.name, item.id));
        // picked by hand: an approved game too, as Play now
        let allow_approved = !item.auto;
        let found = async {
            let game = self.api.game_for(item.id, allow_approved).await?;
            if let Some(why) = &game.not_playable {
                anyhow::bail!("{why}");
            }
            let url = game.play_url.clone().ok_or_else(|| anyhow::anyhow!("the game has no URL"))?;
            let picks = match crate::art::find(&url, &tee).await? {
                Some(p) => Some(Images::Renpy(p)),
                None => crate::art_lists::find(&crate::art::client()?, &url, &tee).await?.map(Images::Named),
            };
            anyhow::Ok((game, url, picks))
        };
        let (game, url, picks) = match step("reading the game's image list", 300, found).await {
            Ok((g, u, Some(p))) => (g, u, p),
            Ok((_, _, None)) => {
                let why = "no image list: only a full run can fill its gallery".to_string();
                finished(0, 0, false, &why, "no_images", json!({}));
                return (Status::NoImages, why, 0);
            }
            Err(e) => {
                let why = format!("{e:#}");
                finished(0, 0, false, &why, "error", json!({}));
                return (Status::Failed, why, 0);
            }
        };
        let run_id = match step("starting the run on the server", 30, self.api.start_run(game.id, allow_approved)).await {
            Ok(id) => id,
            Err(e) => {
                let why = format!("{e:#}");
                finished(0, 0, false, &why, "error", json!({}));
                return (Status::Failed, why, 0);
            }
        };
        let machine = self.settings.lock().unwrap().machine.clone();
        let result = step("fetching its images", 1800, self.images_gallery(slot, &game, allow_approved, run_id, &url, &picks, vision, &phase, &tee)).await;
        let _ = std::fs::remove_dir_all(run_dir(self.browsers.data_dir(), run_id));
        let (kept, uploaded, kept_existing, summary, why) = match result {
            Ok(r) => (r.kept, r.uploaded, r.kept_existing, r.summary, None),
            Err(e) => (0, 0, false, json!({ "url": url, "source": "art" }), Some(format!("{e:#}"))),
        };
        // nothing sent because Stop was pressed: it waits for the next Start
        let stopped = uploaded == 0 && !kept_existing && self.stop.load(Ordering::Relaxed);
        let (status, note) = if stopped {
            (Status::Waiting, "stopped before its upload".to_string())
        } else if let Some(why) = why {
            (Status::Failed, why)
        } else if kept_existing {
            (Status::Done, format!("the gallery it has is better than its {kept} images: kept"))
        } else if uploaded > 0 {
            (Status::Done, format!("{uploaded} images uploaded"))
        } else if kept > 0 {
            (Status::Failed, "the upload failed".into())
        } else {
            (Status::Failed, "none of its images is worth keeping".into())
        };
        tee(format!("[images] {note}"));
        let ok = status == Status::Done;
        let mut summary = summary;
        summary["why it stopped"] = json!(note);
        let outcome = if ok { "art" } else { "error" };
        let log_text = std::mem::take(&mut *run_log.lock().unwrap()).join("\n");
        let sent = self
            .api
            .update_run(run_id, json!({ "outcome": outcome, "summary": summary, "status": if ok { "done" } else { "failed" }, "log": log_text, "machine": machine, "kept": uploaded, "restored": summary["files restored"].as_u64().unwrap_or(0) }))
            .await;
        if let Err(e) = sent {
            log(format!("[images] the run's report was not saved: {e}"));
        }
        finished(kept, uploaded, kept_existing, &note, outcome, summary);
        (status, note, if kept_existing { game.captured } else { uploaded })
    }

    #[allow(clippy::too_many_arguments)]
    async fn images_gallery(
        &self,
        slot: usize,
        game: &Game,
        allow_approved: bool,
        run_id: u64,
        url: &str,
        picks: &Images,
        vision: &Arc<crate::vision::Vision>,
        phase: &(impl Fn(&str) + Sync),
        tee: &Log,
    ) -> Result<ImagesResult> {
        let settings = self.settings.lock().unwrap().clone();
        let t0 = std::time::Instant::now();
        let engine = match picks {
            Images::Renpy(_) => "renpy",
            Images::Named(p) => p.kind.engine(),
        };
        let mut strip = crate::player::strip::Strip::new(engine);
        strip.keep_on_disk(run_dir(self.browsers.data_dir(), run_id).join("art"));
        // the local models look at each picture while the next ones download
        let checks = Arc::new(crate::player::strip::Background::start(vision.clone()));
        strip.background = Some(checks.clone());
        let http = crate::art::client()?;
        let restored = match picks {
            Images::Renpy(p) => {
                crate::art::fetch(&http, url, p, &mut strip, tee).await;
                0
            }
            Images::Named(p) => {
                // the server's paths are under the page's folder: a game in `www/` is not repaired
                let repair = (game.repairable && p.base == crate::art::base_of(url)).then_some((&self.api, game.id));
                crate::art_lists::fetch(&http, p, repair, &mut strip, &self.stop, tee).await
            }
        };
        let fetched = strip.shots.len();
        anyhow::ensure!(!self.stop.load(Ordering::Relaxed), "stopped");
        anyhow::ensure!(fetched > 0, "none of its images is a full scene: only a full run can fill its gallery");
        let ai_client = Arc::new(crate::ai_client::AiClient::new(self.api.clone(), settings.ai_keys.clone()));
        if settings.claude {
            ai_client.refresh_caps().await;
        }
        phase("choosing");
        // how far the local models are, on the worker's card
        let card = |segment: Option<String>| {
            let progress = Progress { engine: engine.into(), distinct: fetched as u32, segment, ..Default::default() };
            let _ = self.events.send(Event::Progress { slot, game_id: game.id, progress, restored: restored as u32, ai_calls: 0 });
        };
        while let Some((n, of)) = checks.waiting() {
            anyhow::ensure!(!self.stop.load(Ordering::Relaxed), "stopped");
            card(Some(format!("checking {n} of {of} images")));
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        drop(checks);
        let checked = t0.elapsed().as_secs();
        card(Some("Claude picks the best".into()));
        let judge = async {
            if game.captured >= 10 {
                judge_gallery(&self.api, vision, &ai_client, &settings, Some(run_id), game, tee).await
            } else {
                None
            }
        };
        let ((mut picked, mut choice), old) = tokio::join!(choose_gallery(&strip, vision, &ai_client, &settings, Some(run_id), game, tee), judge);
        let records = choice.as_object_mut().and_then(|o| o.remove("records"));
        phase("uploading");
        card(None);
        let chosen = t0.elapsed().as_secs();
        crate::border::crop_picks(&strip, &mut picked, tee);
        let kept = picked.len();
        let better = beats_old(old, game, kept, &mut choice, tee);
        let (uploaded, kept_existing) = self.upload_picks(game, run_id, &picked, better, allow_approved, tee).await;
        if let Some(Value::Array(rows)) = records.filter(|r| r.as_array().is_some_and(|a| !a.is_empty())) {
            if let Err(e) = self.api.put_candidates(run_id, &rows).await {
                tee(format!("[pick] candidates not saved: {e}"));
            }
        }
        tee(format!("[art] {kept} picked of {fetched} in {}s (fetched and checked {checked}s, chosen {}s, uploaded {}s)", t0.elapsed().as_secs(), chosen - checked, t0.elapsed().as_secs() - chosen));
        let summary = json!({ "url": url, "engine": engine, "source": "art", "art fetched": fetched, "files restored": restored, "uploaded": uploaded, "choosing": choice });
        Ok(ImagesResult { kept, uploaded, kept_existing, summary })
    }

    async fn play_run(&self, slot: usize, claim: &Claim, run_id: u64, url: &str, log: &Log) -> Result<()> {
        // this game's "finish now" flag (the memory guard), for all its rounds
        let finish = self.finish_flag(slot);
        let game = claim.game.clone();
        let mut play_url = url.to_string();
        let mut fixes: Vec<String> = Vec::new();
        let settings = self.settings.lock().unwrap().clone();
        let phase = |p: &str| {
            self.set_phase(slot, p);
            let _ = self.events.send(Event::Phase { slot, game_id: Some(game.id), game: Some(game.name.clone()), phase: p.into() });
        };
        let mut run_log: Arc<Mutex<Vec<String>>> = Arc::default();
        let tee: Log = {
            let (log, lines) = (log.clone(), run_log.clone());
            Arc::new(move |line: String| {
                let mut l = lines.lock().unwrap();
                if l.len() < 4000 {
                    l.push(line.clone());
                }
                log(line);
            })
        };

        let ai_client = Arc::new(crate::ai_client::AiClient::new(self.api.clone(), settings.ai_keys.clone()));
        if settings.jev || settings.claude {
            ai_client.refresh_caps().await;
        }
        let mut t = Tester::new(ai_client.clone(), game.id, &claim.memory, &claim.related_memory, tee.clone());
        t.use_jev = settings.jev;
        t.use_claude = settings.claude;
        let tester = Arc::new(t);
        tester.set_run(run_id);
        let ai_on = settings.jev || settings.claude;
        // a Ren'Py web build's own art (art.rs): the game is still played, shorter, for
        // its health and repairs; the art joins the run's shots before the choice
        // its images are in the gallery already (Images only): played for its repairs, and
        // the gallery left as it is
        let repair_only = self.images.as_ref().is_some_and(|q| q.has_enough(game.id));
        if repair_only {
            tee("Its images are in the gallery already: a short play for repairs only".into());
        }
        let art_picks = if settings.art_first && !repair_only { crate::art::plan(url, &tee).await } else { None };
        let short = repair_only || art_picks.as_ref().is_some_and(|p| p.len() >= ART_PLENTY);
        let play_secs = if short { settings.minutes.min(ART_PLAY_MINUTES) * 60 } else { settings.minutes * 60 };
        let mut played_secs = 0u64;
        let mut doctored = false;
        let mut best: Option<(Outcome, Session, Monitor, Tab)> = None;
        let mut restored_before = 0;
        for round in 0..=settings.heal_rounds {
            phase("opening window");
            // once more on a timeout: right after a sleep, every worker's first start timed
            // out (Nov 18, 4 games lost); the next launch ends the stuck one on its profile
            let mut host = match step("starting this worker's Chrome", 60, self.browsers.for_slot(slot)).await {
                Ok(h) => h,
                Err(e) => {
                    tee(format!("{e:#}: trying once more"));
                    self.browsers.kill_slot(slot).await;
                    step("starting this worker's Chrome (second try)", 90, self.browsers.for_slot(slot)).await?
                }
            };
            let tab = match step("opening the game window", 30, host.open_tab(slot, settings.show)).await {
                Ok(t) => t,
                Err(e) => {
                    tee(format!("{e:#}: a fresh Chrome, once more"));
                    self.browsers.kill_slot(slot).await;
                    host = step("starting this worker's Chrome (second try)", 90, self.browsers.for_slot(slot)).await?;
                    step("opening the game window (second try)", 30, host.open_tab(slot, settings.show)).await?
                }
            };
            phase("preparing");
            let monitor = match step("preparing the game window", 30, self.prepare(&tab, &game, &tee)).await {
                Ok(m) => m,
                Err(e) => {
                    host.close_tab(tab).await;
                    return Err(e);
                }
            };
            if let Err(e) = step("loading the game page", 30, raw(&tab.page, "Page.navigate", json!({ "url": play_url }))).await {
                monitor.detach();
                host.close_tab(tab).await;
                return Err(e);
            }
            tee(format!("Loading {play_url}{}", if round > 0 { format!(" (heal round {round})") } else { String::new() }));
            phase("loading game");
            // the smoke test a tester runs first: is there a game here at all?
            if round == 0 {
                let gt = GameTab::new(tab.page.clone());
                let mut problem = crate::health::check(&gt, &monitor, &play_url).await;
                if problem.is_some() {
                    // the obvious next address: a folder's index.html
                    if let Some(alt) = crate::health::index_variant(&play_url) {
                        if crate::health::exists(&alt).await {
                            tee(format!("[health] {}: trying {alt}", problem.clone().unwrap_or_default()));
                            fixes.push(format!("tried {alt}"));
                            monitor.clear_documents();
                            let _ = raw(&tab.page, "Page.navigate", json!({ "url": alt })).await;
                            play_url = alt;
                            problem = crate::health::check(&gt, &monitor, &play_url).await;
                        } else {
                            fixes.push(format!("{alt} is not there either"));
                        }
                    }
                }
                if let Some(why) = problem {
                    tee(format!("[health] {why}: not playing it{}", if fixes.is_empty() { String::new() } else { format!(" ({})", fixes.join("; ")) }));
                    monitor.detach();
                    host.close_tab(tab).await;
                    return Err(Broken(format!("{why}{}", if fixes.is_empty() { String::new() } else { format!(" ({})", fixes.join("; ")) })).into());
                }
                tee("[health] the game page loaded".into());
            }
            if round == 0 && slot == 0 {
                // a GPU check: SwiftShader is software rendering, 5-10x slower
                if let Some(gl) = GameTab::new(tab.page.clone()).ev_named("WEBGL_JS", None).await {
                    let gl = gl.as_str().unwrap_or_default().to_string();
                    tee(format!("[gpu] {gl}"));
                    if gl.to_lowercase().contains("swiftshader") {
                        tee("[gpu] no GPU in this Chrome: games will be slow. Try \"Watch the games in Chrome windows\" in Settings.".into());
                    }
                }
            }

            let gt = GameTab::new(tab.page.clone());
            let tx = self.events.clone();
            let (gid, mon, t2) = (game.id, monitor.clone(), tester.clone());
            // at most 2 a second: the player ticks far more often, and each event
            // re-renders the window's row and card (it made the panel sluggish)
            let last_sent = Arc::new(Mutex::new(std::time::Instant::now() - Duration::from_secs(1)));
            let st = self.slot_state.clone();
            let progress = Arc::new(move |p: Progress| {
                if let Some(s) = st.lock().unwrap().get_mut(&slot) {
                    s.active = std::time::Instant::now();
                }
                {
                    let mut l = last_sent.lock().unwrap();
                    if l.elapsed() < Duration::from_millis(500) {
                        return;
                    }
                    *l = std::time::Instant::now();
                }
                let calls = t2.jev_calls.load(Ordering::Relaxed) + t2.claude_calls.load(Ordering::Relaxed);
                let _ = tx.send(Event::Progress { slot, game_id: gid, progress: p, restored: mon.restored_count(), ai_calls: calls });
            });
            let mut session = Session::new(gt.clone(), game.clone(), tee.clone(), progress, self.stop.clone());
            session.finish_now = finish.clone();
            // a wide pool of candidates, full size on disk (memory keeps 480 px copies)
            session.pool = Some(POOL);
            session.segments = settings.segments;
            session.strip.keep_on_disk(run_dir(self.browsers.data_dir(), run_id).join(format!("round-{round}")));
            // the local models analyse each shot while the game plays (choosing then has
            // little left to do)
            if settings.curate && !repair_only {
                if let Some(v) = self.vision.get().cloned().flatten() {
                    session.strip.background = Some(Arc::new(crate::player::strip::Background::start(v)));
                }
            }
            let tx = self.events.clone();
            let gid = game.id;
            session.on_shot = Some(Arc::new(move |n, jpeg, score| {
                // a preview for the window, not the full-size shot: the window kept
                // every run's full shots (0.5-1 MB each) and grew to gigabytes
                let _ = tx.send(Event::Shot { slot, game_id: gid, n, score, jpeg_b64: base64::engine::general_purpose::STANDARD.encode(preview_jpeg(&jpeg)) });
            }));
            session.helper = if ai_on { Some(tester.clone() as Arc<dyn Helper>) } else { self.helper.clone() };
            let health = tokio::spawn(watch_health(gt.clone(), self.events.clone(), slot, game.id));
            phase("playing");
            let secs = if short { play_secs.min(ART_PLAY_MAX_SECS - played_secs) } else { play_secs };
            let t_play = std::time::Instant::now();
            let outcome = session.run(secs, settings.keep, POOL * 2).await;
            played_secs += t_play.elapsed().as_secs();
            // under a minute left of a short game's play: no replay
            let spent = short && played_secs + 60 > ART_PLAY_MAX_SECS;
            health.abort();

            let restored = monitor.restored_count();
            let mut new_fixes = restored > restored_before;
            restored_before = restored;
            let kept = session.strip.pick_best(settings.keep as usize).len() as u32;
            // the doctor: a weak run with nothing repaired gets one Claude look at where it
            // ended; its click is remembered and the game played again with it
            // (not a game the memory guard ended: a replay would only grow as big again)
            let for_memory = finish.load(Ordering::Relaxed);
            if kept < settings.min_kept && !new_fixes && !for_memory && !spent && settings.doctor && settings.claude && !doctored && round < settings.heal_rounds {
                doctored = true;
                let errs: Vec<String> = monitor.errors().iter().take(8).map(|e| format!("{} {} {}", e.kind, e.status.map(|s| s.to_string()).unwrap_or_default(), e.url.clone().or(e.text.clone()).unwrap_or_default())).collect();
                let evidence = format!("ended with \"{}\", {kept} screenshots kept, {} lines of dialogue; errors: {}", outcome.reason, outcome.lines, if errs.is_empty() { "none".into() } else { errs.join("; ") });
                new_fixes = tester.doctor(&session, &evidence).await;
                if !new_fixes {
                    tee("[doctor] its move changed nothing on the screen: no replay".into());
                }
            }
            let better = best.as_ref().map(|(o, s, _, _)| kept > s.strip.pick_best(settings.keep as usize).len() as u32 || o.distinct == 0).unwrap_or(true);
            if better {
                if let Some((_, _, m, t)) = best.take() {
                    m.detach();
                    host.close_tab(t).await;
                }
                best = Some((outcome.clone(), session, monitor, tab));
            } else {
                monitor.detach();
                host.close_tab(tab).await;
            }
            // heal: a weak run with files fixed during it gets another go
            if kept >= settings.min_kept || !new_fixes || for_memory || spent || self.stop.load(Ordering::Relaxed) || round == settings.heal_rounds {
                break;
            }
            // the round kept for its shots stops playing: two copies of the game ran
            // in one Chrome while the next round played
            if let Some((_, _, _, t)) = &best {
                let _ = raw(&t.page, "Page.navigate", json!({ "url": "about:blank" })).await;
            }
            phase("healing");
            tee(format!("[heal] {kept} kept and {restored} files restored: playing again with them in place"));
        }

        let (outcome, mut session, monitor, tab) = best.expect("at least one round");
        tester.save_memory().await;
        // the game's own art beside what play kept (not when the page never loaded)
        let mut art_got = 0;
        if let Some(picks) = &art_picks {
            if outcome.outcome != "broken_load" && !self.stop.load(Ordering::Relaxed) {
                phase("fetching art");
                if let Ok(http) = crate::art::client() {
                    let before = session.strip.shots.len();
                    crate::art::fetch(&http, &play_url, picks, &mut session.strip, &tee).await;
                    art_got = session.strip.shots.len() - before;
                }
            }
        }
        phase("uploading");
        // approved while it played? then its gallery is not ours to change
        let approved_meanwhile = match self.api.game_for(game.id, claim.allow_approved).await {
            Ok(g) => g.not_playable,
            Err(_) => None,
        };
        if let Some(why) = &approved_meanwhile {
            tee(format!("[upload] skipped: {why}"));
        }
        // a run that found nothing playable uploads nothing (a tester does not put
        // what they saw of a dead game in its gallery)
        // (the game's own art still counts when play went round on a menu: the page ran)
        let nothing = matches!(outcome.outcome.as_str(), "unresponsive" | "loop" | "broken_load") && outcome.distinct <= 1 && art_got == 0;
        if nothing {
            tee(format!("[upload] skipped: the run ended {} with {} new shot(s)", outcome.outcome, outcome.distinct));
        }
        let vision = if settings.curate { self.vision.get().cloned().flatten() } else { None };
        let mut choice = json!(null);
        let mut records: Option<Value> = None;
        // the old gallery is judged while the new one is chosen (needed when it has more
        // shots than the picks: 10 at the least)
        let mut old_gallery = None;
        let mut picked: Vec<(Vec<u8>, Option<String>)> = if nothing || repair_only || approved_meanwhile.is_some() {
            Vec::new()
        } else if let Some(vision) = vision {
            phase("choosing");
            let judge = async {
                if game.captured >= 10 {
                    judge_gallery(&self.api, &vision, &ai_client, &settings, Some(run_id), &game, &tee).await
                } else {
                    None
                }
            };
            let ((p, mut note), old) = tokio::join!(choose_gallery(&session.strip, &vision, &ai_client, &settings, Some(run_id), &game, &tee), judge);
            records = note.as_object_mut().and_then(|o| o.remove("records"));
            choice = note;
            old_gallery = old;
            p
        } else {
            if settings.curate {
                tee("[pick] local vision models not ready yet: the score-only pick".into());
            }
            session.strip.pick_best(settings.keep as usize + 8).iter().filter_map(|k| k.full().ok()).map(|j| (j, None)).collect()
        };
        // the score-only pick: OCR (free) and the namer, then the best `keep`
        if choice.is_null() {
            if crate::ocr::available() {
                let before = picked.len();
                let mut kept = Vec::new();
                for p in picked {
                    let jpeg = p.0.clone();
                    match tokio::task::spawn_blocking(move || crate::ocr::reject(&jpeg)).await.ok().flatten() {
                        Some(why) => tee(format!("[ocr] dropped a frame: {why}")),
                        None => kept.push(p),
                    }
                }
                picked = kept;
                if picked.len() < before {
                    tee(format!("[ocr] {} of {before} kept", picked.len()));
                }
            }
            if settings.namer && settings.claude && !picked.is_empty() {
                phase("naming");
                let jpegs: Vec<Vec<u8>> = picked.iter().map(|p| p.0.clone()).collect();
                if let Some(verdicts) = ai::review_shots(&ai_client, Some(run_id), &game.name, &jpegs, &tee).await {
                    picked = picked.into_iter().zip(verdicts).filter_map(|((j, _), v)| v.map(|alt| (j, Some(alt).filter(|a| !a.is_empty())))).collect();
                }
            }
            if picked.len() > settings.keep as usize {
                let scored: Vec<(usize, f32)> = picked.iter().enumerate().map(|(i, p)| (i, image::load_from_memory(&p.0).map(|im| crate::shots::Frame::of(&im).score).unwrap_or(0.0))).collect();
                let mut order = scored.clone();
                order.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
                let keep: std::collections::HashSet<usize> = order.iter().take(settings.keep as usize).map(|(i, _)| *i).collect();
                picked = picked.into_iter().enumerate().filter(|(i, _)| keep.contains(i)).map(|(_, p)| p).collect();
            }
        }
        phase("uploading");
        // the game's own frame around its art (an inset picture) is not part of a shot
        crate::border::crop_picks(&session.strip, &mut picked, &tee);
        let total = picked.len();
        // a larger gallery is replaced when its good, distinct shots are fewer than ours
        // (spec/screens-jev-rules.md K)
        let better = !choice.is_null() && beats_old(old_gallery, &game, total, &mut choice, &tee);
        let (uploaded, mut kept_existing) = self.upload_picks(&game, run_id, &picked, better, claim.allow_approved, &tee).await;
        let repaired = repair_only && !nothing;
        if repaired {
            kept_existing = true;
            tee(format!("Played for repairs: {} files restored, the gallery left as it is", monitor.restored_count()));
        }
        if uploaded > 0 {
            tee(format!("Uploaded {uploaded} shots to the gallery."));
        }
        // the gallery choice's feedback record (off the play path: a failure is only logged)
        if let Some(Value::Array(rows)) = records.take() {
            if !rows.is_empty() {
                if let Err(e) = self.api.put_candidates(run_id, &rows).await {
                    tee(format!("[pick] candidates not saved: {e}"));
                }
            }
        }
        let log_text = std::mem::take(&mut *run_log.lock().unwrap()).join("\n");
        run_log = Arc::default();
        drop(run_log);
        let status = if total == 0 && !repaired { "failed" } else { "done" };
        let console: Vec<String> = monitor.errors().iter().filter(|e| e.kind == "js" || e.kind == "console").take(5).filter_map(|e| e.text.clone()).collect();
        let summary = json!({
            "url": play_url,
            "fixes": if fixes.is_empty() { "none".to_string() } else { fixes.join("; ") },
            "document": monitor.document_status(&play_url),
            "engine": outcome.engine,
            "lines": outcome.lines,
            "new shots": outcome.distinct,
            "art fetched": art_got,
            "uploaded": uploaded,
            "files restored": monitor.restored_count(),
            "missing on the original": monitor.missing_upstream().len(),
            "still missing": monitor.missing().len(),
            "failed requests": monitor.failed_requests(),
            "console errors": console,
            "why it stopped": outcome.reason,
            "segments": outcome.segments,
            "choosing": choice,
        });
        let missing_upstream = monitor.missing_upstream();
        let answer = self
            .api
            .update_run(run_id, json!({
                "outcome": outcome.outcome,
                "summary": summary,
                "status": status,
                "errors": monitor.errors_for_server(),
                "log": log_text,
                "restored": monitor.restored_count(),
                "machine": settings.machine,
                "kept": uploaded,
                "missing_upstream": missing_upstream,
            }))
            .await
            .ok();
        // the original lacks files and the run did not play: the server flags it and
        // no machine plays it again until an admin clears it
        let broken_at_source = answer.as_ref().and_then(|a| a["broken_at_source"].as_bool()) == Some(true);
        if broken_at_source {
            log(format!(
                "Broken at the source: the original is missing {} game file(s) too ({}). Not played again until cleared under Broken games.",
                missing_upstream.len(),
                missing_upstream.iter().take(3).cloned().collect::<Vec<_>>().join(", ")
            ));
        }
        monitor.detach();
        if let Ok(host) = self.browsers.for_slot(slot).await {
            host.close_tab(tab).await;
        }
        let _ = self.events.send(Event::Finished {
            slot,
            game_id: game.id,
            game: game.name.clone(),
            kept: total as u32,
            uploaded,
            kept_existing,
            reason: outcome.reason.clone(),
            outcome: outcome.outcome.clone(),
            summary: summary.clone(),
        });
        if broken_at_source && status == "failed" {
            let why = format!("broken at the source: the original is missing {} game file(s)", missing_upstream.len());
            return Err(anyhow::Error::new(Broken(why.clone())).context(Reported(why)));
        }
        if status == "failed" && matches!(outcome.outcome.as_str(), "unresponsive" | "loop") && outcome.distinct <= 1 && art_got == 0 {
            return Err(anyhow::Error::new(Broken(outcome.reason.clone())).context(Reported(outcome.reason.clone())));
        }
        if status == "failed" {
            let why = format!("nothing worth keeping ({})", outcome.reason);
            return Err(anyhow::anyhow!(why.clone()).context(Reported(why)));
        }
        Ok(())
    }

}

/// Where a game's own images come from: a Ren'Py web build's list (art.rs), or the names
/// in a Twine page or RPG Maker event files (art_lists.rs).
enum Images {
    Renpy(Vec<crate::art::Art>),
    Named(crate::art_lists::Plan),
}

/// What `Runner::images_gallery` made of a game's images.
struct ImagesResult {
    kept: usize,
    uploaded: u32,
    kept_existing: bool,
    summary: Value,
}

/// A gallery larger than this run's `total` picks: whether its good, distinct shots are
/// no more than ours, so it is replaced all the same (noted in `choice`).
fn beats_old(old: Option<OldGallery>, game: &Game, total: usize, choice: &mut Value, log: &Log) -> bool {
    let Some(old) = old.filter(|_| total > 0 && game.captured as usize > total) else { return false };
    let better = total >= old.good;
    log(format!(
        "[pick] old gallery: {} shots, {} good and distinct ({} repeats, rejected {:?}): {}",
        old.total,
        old.good,
        old.repeats,
        old.rejected,
        if better { "replaced by this run's picks" } else { "better than this run: kept" }
    ));
    choice["old gallery"] = json!({ "shots": old.total, "good": old.good, "repeats": old.repeats, "rejected": old.rejected, "replaced": better });
    better
}

/// What the gallery a run would replace is worth (spec/screens-jev-rules.md K).
pub struct OldGallery {
    pub total: usize,
    /// shots that pass the rejects, show no dialogue box and repeat no other
    pub good: usize,
    pub repeats: usize,
    pub rejected: std::collections::BTreeMap<&'static str, u32>,
}

/// Judges the gallery's captured shots (the app's and the scraper's, never an admin's) by
/// the gallery rules: the local models and Haiku, the same rejects, repeats counted once.
/// None when it can't (Claude off, nothing captured, the downloads failed).
pub async fn judge_gallery(
    api: &Api,
    vision: &Arc<crate::vision::Vision>,
    ai: &crate::ai_client::AiClient,
    settings: &Settings,
    run_id: Option<u64>,
    game: &Game,
    log: &Log,
) -> Option<OldGallery> {
    use crate::{curate, select};
    if !settings.claude {
        return None;
    }
    let list = api.screenshots(game.id).await.ok()?;
    let urls: Vec<String> = list["data"]
        .as_array()?
        .iter()
        .filter(|m| matches!(m["source"].as_str(), Some("browser-capture") | Some("pghub-capture")))
        .filter_map(|m| m["url"].as_str().map(String::from))
        .take(40)
        .collect();
    let mut imgs = Vec::new();
    let mut analyses = Vec::new();
    let mut mosaic: Vec<bool> = Vec::new();
    // 6 downloads at a time (one after another, 40 took most of a minute)
    use futures::StreamExt;
    // (boxed: a borrowing stream combinator is not Send for every lifetime)
    type Get<'a> = std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<Vec<u8>>> + Send + 'a>>;
    let gets: Vec<Get<'_>> = urls.iter().map(|u| -> Get<'_> { Box::pin(api.image(u)) }).collect();
    let downloads: Vec<anyhow::Result<Vec<u8>>> = futures::stream::iter(gets).buffered(6).collect().await;
    for got in downloads {
        let Ok(bytes) = got else { continue };
        let v = vision.clone();
        let done = tokio::task::spawn_blocking(move || {
            let img = image::load_from_memory(&bytes).ok()?;
            let img = if img.width() > 1280 { img.resize(1280, 1280, image::imageops::FilterType::Triangle) } else { img };
            let a = v.analyze(&img).ok();
            let art = select::exposure(&crate::shots::Frame::of(&img).stats);
            let pix = crate::mosaic::pixelated(&img);
            Some((img, a, art, pix))
        })
        .await
        .ok()
        .flatten();
        if let Some(d) = done {
            imgs.push(d.0);
            analyses.push((d.1, d.2));
            mosaic.push(d.3);
        }
    }
    if imgs.is_empty() || imgs.len() * 2 < urls.len() {
        log(format!("[pick] old gallery: only {} of {} shots downloaded: not judged", imgs.len(), urls.len()));
        return None;
    }
    // the game's frame around inset art (black bands): not a good shot, the run crops it
    let framed = crate::border::framed(&imgs);
    let open: Vec<usize> = (0..imgs.len()).filter(|&i| !mosaic[i] && analyses[i].0.as_ref().map(local_open).unwrap_or(true)).collect();
    let pics: Vec<image::DynamicImage> = open.iter().map(|&i| imgs[i].clone()).collect();
    let mut ratings: Vec<Option<curate::Rating>> = vec![None; imgs.len()];
    for (&i, r) in open.iter().zip(curate::rate(ai, run_id, &game.name, &pics, 640, log).await) {
        ratings[i] = r;
    }
    let cands: Vec<select::Candidate> = (0..imgs.len())
        .map(|i| {
            let (a, art) = (&analyses[i].0, analyses[i].1);
            let r = ratings[i].as_ref();
            select::Candidate {
                id: i,
                t: i as f32 * 1000.0, // no time: never "close in time"
                rated: r.is_some(),
                women: r.map(|r| r.women).unwrap_or(0),
                men: r.map(|r| r.men).unwrap_or(0),
                kind: r.map(|r| r.kind.clone()).unwrap_or_default(),
                framing: r.map(|r| select::Framing::parse(&r.framing)),
                dialogue_box: r.map(|r| r.dialogue_box).unwrap_or(false),
                text_heavy: r.map(|r| r.text_heavy).unwrap_or(false),
                minor_risk: r.map(|r| r.minor_risk).unwrap_or(false),
                tags: r.map(|r| r.tags.clone()).unwrap_or_default(),
                place: r.map(|r| r.place.clone()).filter(|p| !p.is_empty()),
                local_woman: a.as_ref().map(|a| a.woman).unwrap_or(r.map(|r| r.women >= 1).unwrap_or(false)),
                local_child: a.as_ref().map(|a| a.tags.get("child").copied().unwrap_or(0.0) >= crate::vision::CHILD_TAG).unwrap_or(false),
                close_up: r.map(|r| r.framing == "close-up").unwrap_or(false),
                art,
                cg: false,
                clean: !r.map(|r| r.dialogue_box).unwrap_or(false),
                blurry: false,
                pixelated: mosaic[i],
                who: Vec::new(),
                clip: a.as_ref().map(|a| a.clip.clone()).unwrap_or_default(),
                seg: None,
            }
        })
        .collect();
    Some(count_good(&cands, &framed))
}

/// The old gallery's good, distinct shots: past the rejects, no dialogue box, no frame
/// of the game's around inset art, and not
/// a repeat (similarity >= 0.7) of a better one already counted.
fn count_good(cands: &[crate::select::Candidate], framed: &[bool]) -> OldGallery {
    use crate::select;
    let mut rejected: std::collections::BTreeMap<&'static str, u32> = Default::default();
    let mut ok: Vec<&select::Candidate> = Vec::new();
    for (i, c) in cands.iter().enumerate() {
        match select::reject(c) {
            Some(why) => *rejected.entry(why).or_default() += 1,
            None if framed.get(i).copied().unwrap_or(false) => *rejected.entry("the game's frame around it").or_default() += 1,
            None if c.dialogue_box => *rejected.entry("a dialogue box").or_default() += 1,
            None => ok.push(c),
        }
    }
    ok.sort_by(|a, b| select::score(b).partial_cmp(&select::score(a)).unwrap_or(std::cmp::Ordering::Equal));
    let mut counted: Vec<&select::Candidate> = Vec::new();
    let mut repeats = 0;
    for c in ok {
        if counted.iter().any(|k| select::similarity(k, c) >= 0.7) {
            repeats += 1;
        } else {
            counted.push(c);
        }
    }
    OldGallery { total: cands.len(), good: counted.len(), repeats, rejected }
}

/// The local models leave the shot open for Claude: a woman found (no woman is rejected
/// whatever Claude says). A child-type tag is rated too, then has the second look.
fn local_open(a: &crate::vision::Analysis) -> bool {
    a.woman
}

/// Choose the gallery from a run's candidates (spec/screens-jev-rules.md, G-J): the local
/// vision pass, Claude Haiku's rating (a shot they disagree on about a woman is asked
/// again, alone), "same woman" (CCIP, plus Claude Sonnet's grouping on 3D games), the
/// varied pick with its caps, and Claude Sonnet's final look. Returns the picks (full
/// JPEG, alt text) best first, and a note for the run's report.
pub async fn choose_gallery(
        strip: &crate::player::strip::Strip,
        vision: &Arc<crate::vision::Vision>,
        ai: &crate::ai_client::AiClient,
        settings: &Settings,
        run_id: Option<u64>,
        game: &Game,
        log: &Log,
    ) -> (Vec<(Vec<u8>, Option<String>)>, Value) {
        use crate::{curate, select, vision as vz};
        let shots = &strip.shots;
        let n = shots.len();
        let t0 = std::time::Instant::now();
        // the full images, decoded once at most 1280 px (models) and 640 px (Claude)
        let mut full: Vec<Option<image::DynamicImage>> = Vec::with_capacity(n);
        let mut mosaic: Vec<bool> = Vec::with_capacity(n);
        let mut analyses: Vec<Option<vz::Analysis>> = Vec::with_capacity(n);
        // what the local models did during play (the queue drained first)
        let mut pre = match strip.background.clone() {
            Some(b) => tokio::task::spawn_blocking(move || b.finish()).await.unwrap_or_default(),
            None => Default::default(),
        };
        let mut reused = 0usize;
        for k in shots {
            let (v, bytes) = (vision.clone(), k.full().ok());
            let done = pre.remove(&k.order).filter(|(g, _)| *g == k.gen).map(|(_, a)| a);
            reused += done.is_some() as usize;
            let (img, a, pix) = tokio::task::spawn_blocking(move || {
                let img = bytes.and_then(|b| image::load_from_memory(&b).ok()).map(|i| if i.width() > 1280 { i.resize(1280, 1280, image::imageops::FilterType::Triangle) } else { i });
                let a = done.or_else(|| img.as_ref().and_then(|i| v.analyze(i).ok()));
                let pix = img.as_ref().map(crate::mosaic::pixelated).unwrap_or(false);
                (img, a, pix)
            })
            .await
            .unwrap_or((None, None, false));
            full.push(img);
            analyses.push(a);
            mosaic.push(pix);
        }
        log(format!("[pick] {n} candidates analysed locally in {}s ({reused} during play)", t0.elapsed().as_secs()));
        if mosaic.iter().any(|&m| m) {
            log(format!("[pick] {} of {n} candidates pixelated (taken mid-transition): left out", mosaic.iter().filter(|&&m| m).count()));
        }
        let blank = || image::DynamicImage::new_rgb8(64, 36);
        let img_of = |i: usize| full[i].clone().unwrap_or_else(blank);
        // Haiku rates only shots the local models leave open: no woman found locally, or a
        // child-type tag, is rejected whatever Claude says (select::reject); a shot the
        // local models could not read is rated
        let to_rate: Vec<usize> = (0..n).filter(|&i| !mosaic[i] && analyses[i].as_ref().map(|a| local_open(a)).unwrap_or(true)).collect();
        let mut ratings: Vec<Option<curate::Rating>> = vec![None; n];
        let mut women_made: std::collections::HashMap<(usize, usize), Option<Vec<f32>>> = Default::default();
        if settings.claude && !to_rate.is_empty() {
            let pics: Vec<image::DynamicImage> = to_rate.iter().map(|&i| img_of(i)).collect();
            // while Claude rates them, the women's features (needed below, 1-3 s each) are
            // made here; what is not ready when its answers are in is made below
            let rated = AtomicBool::new(false);
            let rate = async {
                let r = curate::rate(ai, run_id, &game.name, &pics, 640, log).await;
                rated.store(true, Ordering::Relaxed);
                r
            };
            let features = async {
                let mut made = std::collections::HashMap::new();
                for &i in &to_rate {
                    let (Some(a), Some(img)) = (analyses[i].as_ref(), full[i].as_ref()) else { continue };
                    for (k, p) in a.women().into_iter().enumerate() {
                        if rated.load(Ordering::Relaxed) {
                            return made;
                        }
                        let (v, im, p) = (vision.clone(), img.clone(), p.clone());
                        made.insert((i, k), tokio::task::spawn_blocking(move || v.ccip_for(&im, &p).ok()).await.ok().flatten());
                    }
                }
                made
            };
            let (rs, made) = tokio::join!(rate, features);
            women_made = made;
            for (&i, r) in to_rate.iter().zip(rs) {
                ratings[i] = r;
            }
        }
        log(format!("[pick] {} of {n} sent to Claude (the rest have no woman by the local models)", to_rate.len()));
        // the local models find a woman and Claude none: asked again, alone and larger
        // (at most 10 a game; the other way round the local check rejects it anyway)
        let disagree: Vec<usize> = (0..n)
            .filter(|&i| matches!((&ratings[i], &analyses[i]), (Some(r), Some(a)) if r.women == 0 && a.woman))
            .take(if settings.claude { 10 } else { 0 })
            .collect();
        let asked = disagree.len();
        // one call with each of them (Claude still sees each image on its own, labelled),
        // larger than the first time
        let picked_again: Vec<image::DynamicImage> = disagree.iter().map(|&i| img_of(i)).collect();
        let again: Vec<(usize, Option<curate::Rating>)> = if picked_again.is_empty() {
            Vec::new()
        } else {
            disagree.iter().copied().zip(curate::rate(ai, run_id, &game.name, &picked_again, 1024, log).await).collect()
        };
        for (i, r) in again {
            if let Some(r) = r {
                ratings[i] = Some(r);
            }
        }
        // a possible child (Haiku's minor_risk or the local child tag) has a second look
        // by Sonnet; only a clear "child" keeps it out, and no answer keeps it out too
        let local_child = |i: usize| analyses[i].as_ref().map(|a| a.tags.get("child").copied().unwrap_or(0.0) >= vz::CHILD_TAG).unwrap_or(false);
        let claude_child = |i: usize| ratings[i].as_ref().map(|r| r.minor_risk).unwrap_or(false);
        let flagged: Vec<usize> = (0..n).filter(|&i| claude_child(i) || local_child(i)).collect();
        let mut child: Vec<Option<bool>> = vec![None; n];
        if settings.claude && !flagged.is_empty() {
            let look: Vec<usize> = flagged.iter().copied().take(60).collect();
            let pics: Vec<image::DynamicImage> = look.iter().map(|&i| img_of(i)).collect();
            for (&i, v) in look.iter().zip(curate::child_check(ai, run_id, &pics, log).await) {
                child[i] = v;
            }
            let cleared = look.iter().filter(|&&i| child[i] == Some(false)).count();
            let confirmed = look.iter().filter(|&&i| child[i] == Some(true)).count();
            log(format!(
                "[pick] child check: {} flagged (Claude {}, local tagger {}), {cleared} cleared, {confirmed} confirmed, {} unanswered",
                flagged.len(),
                flagged.iter().filter(|&&i| claude_child(i)).count(),
                flagged.iter().filter(|&&i| local_child(i)).count(),
                flagged.len() - cleared - confirmed
            ));
        }
        let is_3d = vz::game_is_3d(&analyses.iter().flatten().collect::<Vec<_>>());
        // candidates
        let mut cands: Vec<select::Candidate> = Vec::with_capacity(n);
        for (i, k) in shots.iter().enumerate() {
            let a = analyses[i].as_ref();
            let r = ratings[i].as_ref();
            let mut tags = r.map(|r| r.tags.clone()).unwrap_or_default();
            // a body tag Claude gave that the local tagger finds no trace of is dropped
            if let Some(a) = a {
                for (t, _) in vz::LOCAL_TAGS.iter().filter(|(t, _)| select::SCORED_BODY.contains(t)) {
                    if tags.get(*t).copied().unwrap_or(false) && a.tags.get(*t).copied().unwrap_or(0.0) < 0.05 {
                        tags.insert(t.to_string(), false);
                    }
                }
            }
            cands.push(select::Candidate {
                id: i,
                t: k.t,
                rated: r.is_some(),
                women: r.map(|r| r.women).unwrap_or(0),
                men: r.map(|r| r.men).unwrap_or(0),
                kind: r.map(|r| r.kind.clone()).unwrap_or_default(),
                framing: r.map(|r| select::Framing::parse(&r.framing)),
                dialogue_box: r.map(|r| r.dialogue_box).unwrap_or(false),
                text_heavy: r.map(|r| r.text_heavy).unwrap_or(false),
                minor_risk: select::still_child(claude_child(i), child[i]),
                tags,
                place: r.map(|r| r.place.clone()).filter(|p| !p.is_empty()).or_else(|| k.place.clone()),
                local_woman: a.map(|a| a.woman).unwrap_or(r.map(|r| r.women >= 1).unwrap_or(false)),
                local_child: select::still_child(local_child(i), child[i]),
                close_up: r.map(|r| r.framing == "close-up").unwrap_or(false),
                art: select::exposure(&k.frame.stats),
                cg: k.cg,
                clean: k.clean,
                blurry: false,
                pixelated: mosaic[i],
                who: Vec::new(),
                clip: a.map(|a| a.clip.clone()).unwrap_or_default(),
                seg: Some(k.seg),
            });
        }
        // the same woman across shots: the women of the shots that pass the rejects
        let mut crops: Vec<(usize, vz::Person, image::DynamicImage)> = Vec::new();
        for c in cands.iter().filter(|c| select::reject(c).is_none()) {
            let (Some(a), Some(img)) = (analyses[c.id].as_ref(), full[c.id].as_ref()) else { continue };
            for (k, p) in a.women().into_iter().enumerate() {
                if crops.len() >= 60 {
                    break;
                }
                let (w, h) = (img.width() as f32, img.height() as f32);
                let (x0, y0) = ((p.bx[0] * w) as u32, (p.bx[1] * h) as u32);
                let cw = ((p.bx[2] - p.bx[0]) * w) as u32;
                let ch = ((p.bx[3] - p.bx[1]) * h) as u32;
                if cw < 24 || ch < 24 {
                    continue;
                }
                let mut p = p.clone();
                p.ccip = match women_made.remove(&(c.id, k)) {
                    Some(f) => f,
                    None => {
                        let (v, im, pp) = (vision.clone(), img.clone(), p.clone());
                        tokio::task::spawn_blocking(move || v.ccip_for(&im, &pp).ok()).await.ok().flatten()
                    }
                };
                crops.push((c.id, p, img.crop_imm(x0, y0, cw, ch)));
            }
        }
        let groups = if is_3d && settings.claude && crops.len() >= 2 {
            curate::group_women(ai, run_id, &crops.iter().map(|c| c.2.clone()).collect::<Vec<_>>(), log).await
        } else {
            None
        };
        let mut parent: Vec<usize> = (0..crops.len()).collect();
        fn root(p: &mut [usize], mut x: usize) -> usize {
            while p[x] != x {
                p[x] = p[p[x]];
                x = p[x];
            }
            x
        }
        for i in 0..crops.len() {
            for j in i + 1..crops.len() {
                let (Some(a), Some(b)) = (&crops[i].1.ccip, &crops[j].1.ccip) else { continue };
                let d = vision.ccip_difference(a, b).unwrap_or(1.0);
                let g = groups.as_ref().map(|g| g[i] == g[j]).unwrap_or(false);
                if vz::same_woman(is_3d, d, &crops[i].1, &crops[j].1, g) {
                    let (ri, rj) = (root(&mut parent, i), root(&mut parent, j));
                    parent[ri] = rj;
                }
            }
        }
        for i in 0..crops.len() {
            let w = root(&mut parent, i);
            let id = crops[i].0;
            if !cands[id].who.contains(&w) {
                cands[id].who.push(w);
            }
        }
        let women = { let mut s: Vec<usize> = cands.iter().flat_map(|c| c.who.clone()).collect(); s.sort(); s.dedup(); s.len() };
        // the varied pick
        let lim = select::Limits { max: settings.keep as usize, min: (settings.keep as usize).min(10), per_woman: is_3d };
        let (ids, left_out) = select::pick(&cands, &lim);
        let mut rejected: std::collections::BTreeMap<&str, u32> = Default::default();
        for c in &cands {
            if let Some(why) = select::reject(c) {
                *rejected.entry(why).or_default() += 1;
            }
        }
        log(format!(
            "[pick] {} picked of {n}: {} women found ({}), rejected {:?}",
            ids.len(),
            women,
            if is_3d { "3D: per-woman limits on" } else { "drawn: no per-woman limits" },
            rejected
        ));
        for (id, why) in left_out.iter().take(12) {
            log(format!("[pick]   #{} left out: {why}", shots[*id].order));
        }
        // Claude Sonnet's last look over the picks and a few runners-up
        let mut finalists = ids.clone();
        let mut spare: Vec<usize> = cands.iter().filter(|c| select::reject(c).is_none() && !ids.contains(&c.id)).map(|c| c.id).collect();
        spare.sort_by(|a, b| select::score(&cands[*b]).partial_cmp(&select::score(&cands[*a])).unwrap_or(std::cmp::Ordering::Equal));
        // up to 10 runners-up (25 pictures at most), so a better shot left out by the caps
        // can still be Claude's choice
        finalists.extend(spare.into_iter().take(25usize.saturating_sub(ids.len()).min(10)));
        let mut order: Vec<(usize, Option<String>)> = ids.iter().map(|i| (*i, ratings[*i].as_ref().map(|r| r.alt.clone()).filter(|a| !a.is_empty()))).collect();
        if settings.claude && finalists.len() >= 2 {
            let pics: Vec<image::DynamicImage> = finalists.iter().map(|i| img_of(*i)).collect();
            let notes: Vec<String> = finalists
                .iter()
                .map(|i| {
                    let c = &cands[*i];
                    let on: Vec<&str> = c.tags.iter().filter(|(_, v)| **v).map(|(k, _)| k.as_str()).collect();
                    format!("{} women, {}, {}, woman {:?}; tags: {}", c.women, c.kind, c.framing.map(|f| format!("{f:?}")).unwrap_or_default(), c.who, on.join(", "))
                })
                .collect();
            if let Some(chosen) = curate::final_pick(ai, run_id, &game.name, &pics, &notes, settings.keep as usize, log).await {
                // Claude's order, kept within the caps, topped up from the varied pick
                let alts: std::collections::HashMap<usize, String> = chosen.iter().map(|(k, alt)| (finalists[*k], alt.clone())).collect();
                let claude_order: Vec<usize> = chosen.iter().map(|(k, _)| finalists[*k]).collect();
                // the gaps are filled from the varied pick, then every accepted shot by score
                let mut rest: Vec<usize> = cands.iter().filter(|c| select::reject(c).is_none() && !ids.contains(&c.id)).map(|c| c.id).collect();
                rest.sort_by(|a, b| select::score(&cands[*b]).partial_cmp(&select::score(&cands[*a])).unwrap_or(std::cmp::Ordering::Equal));
                let kept = select::within_caps(&cands, &claude_order, &ids, &rest, &lim);
                order = kept
                    .into_iter()
                    .map(|i| (i, alts.get(&i).cloned().filter(|a| !a.is_empty()).or_else(|| ratings[i].as_ref().map(|r| r.alt.clone()).filter(|a| !a.is_empty()))))
                    .collect();
            }
        }
        let picked: Vec<(Vec<u8>, Option<String>)> = order.iter().filter_map(|(i, alt)| shots[*i].full().ok().map(|j| (j, alt.clone()))).collect();
        // the feedback record: every candidate, its decision and the models' view (the
        // server keeps it, so an admin's later delete / reorder of a pick is a label)
        let mut position: std::collections::HashMap<usize, usize> = Default::default();
        for (i, _) in order.iter().filter(|(i, _)| shots[*i].full().is_ok()) {
            let p = position.len();
            position.insert(*i, p);
        }
        let records: Vec<Value> = cands
            .iter()
            .map(|c| {
                let a = analyses[c.id].as_ref();
                let r = ratings[c.id].as_ref();
                let (decision, reason) = match (position.get(&c.id), select::reject(c)) {
                    (Some(_), _) => ("picked", None),
                    (None, Some(why)) => ("rejected", Some(why.to_string())),
                    (None, None) if ids.contains(&c.id) => ("left_out", Some("Claude's final pick left it out".to_string())),
                    (None, None) => ("left_out", Some(left_out.get(&c.id).copied().unwrap_or("not chosen").to_string())),
                };
                let on: Vec<&str> = c.tags.iter().filter(|(_, v)| **v).map(|(k, _)| k.as_str()).collect();
                json!({
                    "shot": shots[c.id].order,
                    "decision": decision,
                    "reason": reason,
                    "score": if select::reject(c).is_none() { Some((select::score(c) * 1000.0).round() / 1000.0) } else { None },
                    "position": position.get(&c.id),
                    "file": position.get(&c.id).and_then(|p| run_id.map(|r| format!("b{r}-{:02}", p + 1))),
                    "features": {
                        "local": a.map(|a| json!({"woman": a.woman, "girl": a.girl, "boy": a.boy, "child": a.tags.get("child"), "style3d": a.style3d})),
                        "rated": r.is_some(),
                        "women": c.women, "men": c.men, "kind": c.kind, "framing": c.framing.map(|f| format!("{f:?}")),
                        "place": c.place, "dialogue_box": c.dialogue_box, "text_heavy": c.text_heavy, "cg": c.cg, "art": c.art,
                        "tags": on,
                        "child_flag": {"claude": claude_child(c.id), "local": local_child(c.id), "second_look": child[c.id]},
                        "who": c.who,
                        "seg": c.seg,
                    },
                })
            })
            .collect();
        let note = json!({
            "candidates": n,
            "rated by Claude": ratings.iter().filter(|r| r.is_some()).count(),
            "asked again": asked,
            "rejected": rejected,
            "women found": women,
            "style": if is_3d { "3d" } else { "drawn" },
            "picked": picked.len(),
            "seconds": t0.elapsed().as_secs(),
            // taken out by the worker and sent on its own (not in the run's summary)
            "records": records,
        });
        (picked, note)
}

impl Runner {
    /// Before the game loads: watch it, repair it, and make it play unwatched.
    async fn prepare(&self, tab: &Tab, game: &Game, log: &Log) -> Result<Monitor> {
        let p = &tab.page;
        let repair = game.repairable;
        if !repair {
            log(format!("Auto-repair off: {}.", game.repair_note.clone().unwrap_or_else(|| "this game cannot be repaired".into())));
        }
        let monitor = Monitor::attach(p, self.api.clone(), game.id, game.root(), repair, log.clone()).await?;
        for src in js::init_scripts() {
            raw(p, "Page.addScriptToEvaluateOnNewDocument", json!({ "source": src })).await?;
        }
        if game.engine.as_deref() == Some("renpy") {
            raw(p, "Page.addScriptToEvaluateOnNewDocument", json!({ "source": js::RENPY_HIDE_MENU_JS })).await?;
        }
        // the game must not pause because its window is not the focused one
        raw(p, "Emulation.setFocusEmulationEnabled", json!({ "enabled": true })).await?;
        Ok(monitor)
    }
}

/// What the tuner reads, gathered from every game since its last check.
#[derive(Default)]
struct Health {
    /// (slot, fps) samples since the last check; idle games (no frames drawn) give none
    fps: Vec<(usize, f64)>,
    grab_ms: u64,
}

static HEALTH: Mutex<Health> = Mutex::new(Health { fps: Vec::new(), grab_ms: 0 });

/// The slowest game's typical frame rate: each game's median sample (one dip, a fade or
/// a screenshot, is not a slow game), the lowest of those; games with under 2 samples
/// are left out.
fn worst_median(samples: &[(usize, f64)]) -> Option<f64> {
    let mut slots: Vec<usize> = samples.iter().map(|(s, _)| *s).collect();
    slots.sort_unstable();
    slots.dedup();
    slots
        .into_iter()
        .filter_map(|slot| {
            let mut v: Vec<f64> = samples.iter().filter(|(s, _)| *s == slot).map(|(_, f)| *f).collect();
            if v.len() < 2 {
                return None;
            }
            v.sort_by(|a, b| a.total_cmp(b));
            let m = v.len() / 2;
            Some(if v.len() % 2 == 0 { (v[m - 1] + v[m]) / 2.0 } else { v[m] })
        })
        .min_by(|a, b| a.total_cmp(b))
}

/// One fps sample from two tick counts: None when the game drew nothing (idle between
/// lines: Ren'Py, RPG Maker and HTML games draw only on a change) or the count went
/// back (the page reloaded).
fn fps_sample(last: f64, now: f64, secs: f64) -> Option<f64> {
    (now > last && secs > 0.0).then(|| (now - last) / secs)
}

/// Every 10 s: the game's frame rate (LIVENESS_JS ticks) and a small preview frame for the UI.
/// A step of a game's start, given `secs` at most: a hang names its step.
async fn step<T>(what: &str, secs: u64, fut: impl std::future::Future<Output = Result<T>>) -> Result<T> {
    match tokio::time::timeout(Duration::from_secs(secs), fut).await {
        Ok(r) => r.map_err(|e| e.context(format!("{what} failed"))),
        Err(_) => Err(anyhow::anyhow!("{what} timed out after {secs} s")),
    }
}

async fn watch_health(tab: GameTab, events: Events, slot: usize, game_id: u64) {
    let mut last: Option<(f64, std::time::Instant)> = None;
    let mut first = true;
    loop {
        // the first preview soon after the page loads, then every 10 s
        tokio::time::sleep(Duration::from_secs(if first { 3 } else { 10 })).await;
        first = false;
        let probe: Value = tab.eval(js::PROBE_JS, false).await.unwrap_or_default();
        {
            let mut h = HEALTH.lock().unwrap();
            h.grab_ms = h.grab_ms.max(tab.grab_mean_ms());
        }
        if let Some(t) = probe["ticks"].as_f64().filter(|t| *t > 0.0) {
            let at = std::time::Instant::now();
            if let Some(fps) = last.and_then(|(l, then)| fps_sample(l, t, at.duration_since(then).as_secs_f64())) {
                HEALTH.lock().unwrap().fps.push((slot, fps));
            }
            last = Some((t, at));
        }
        if let Ok(g) = tab.grab(Some(320.0), 60, None).await {
            let _ = events.send(Event::Frame { slot, game_id, jpeg_b64: base64::engine::general_purpose::STANDARD.encode(&g.jpeg) });
        }
    }
}

/// Share of the machine's memory free for new work. On macOS the kernel's own level
/// (`kern.memorystatus_level`, what `memory_pressure` shows as "free percentage": it
/// counts reclaimable memory); sysinfo's free + inactive read about half of that.
/// Distinct candidate shots a run collects before it stops (or the time limit): the
/// gallery's 10-15 are chosen from them (spec/screens-jev-rules.md, section G).
pub const POOL: u32 = 120;

/// Where a run keeps its full-size candidate shots until upload.
pub fn run_dir(data: &std::path::Path, run_id: u64) -> std::path::PathBuf {
    data.join("runs").join(run_id.to_string())
}

/// Run folders left by a crash or a force quit (older than a day): removed at start.
pub fn clean_old_runs(data: &std::path::Path) {
    let Ok(rd) = std::fs::read_dir(data.join("runs")) else { return };
    for e in rd.flatten() {
        let old = e.metadata().and_then(|m| m.modified()).map(|t| t.elapsed().map(|d| d.as_secs() > 86_400).unwrap_or(false)).unwrap_or(false);
        if old {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

/// Games one worker's Chrome plays before it is restarted.
/// 1: a fresh Chrome per game. A closed game's renderer was still holding 1.3-1.8
/// GB ten minutes later beside the next game (measured), and the GPU process grows
/// to ~1 GB; a fresh start costs a couple of seconds.
const CHROME_GAMES: u32 = 1;

/// A small copy of a kept shot for the window (480 px wide).
fn preview_jpeg(jpeg: &[u8]) -> Vec<u8> {
    let Ok(img) = image::load_from_memory(jpeg) else { return jpeg.to_vec() };
    if img.width() <= 480 {
        return jpeg.to_vec();
    }
    let small = img.resize(480, 480, image::imageops::FilterType::Triangle).to_rgb8();
    let mut out = Vec::new();
    match image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 75).encode_image(&small) {
        Ok(()) => out,
        Err(_) => jpeg.to_vec(),
    }
}

/// One game's share of the memory limit: over it, the game is asked to finish. Never
/// under 2.5 GB (most games take 1-2 GB; the heavy ones grow to 4-5 GB).
fn game_cap(limit: u64, target: usize) -> u64 {
    (limit / target.max(1) as u64).max(5 << 29)
}

fn free_memory_share() -> f64 {
    #[cfg(target_os = "macos")]
    if let Ok(o) = std::process::Command::new("sysctl").args(["-n", "kern.memorystatus_level"]).output() {
        if let Ok(level) = String::from_utf8_lossy(&o.stdout).trim().parse::<f64>() {
            return level / 100.0;
        }
    }
    let Ok(mut sys) = sysinfo::System::new() else { return 1.0 };
    sys.refresh_memory();
    let total = sys.total_memory().max(1) as f64;
    sys.available_memory() as f64 / total
}

#[cfg(test)]
mod preview_tests {
    #[test]
    fn a_reported_failure_is_still_fatal_for_the_queue() {
        use super::{Broken, Reported};
        let e = anyhow::Error::new(Broken("no".into())).context(Reported("no".into()));
        assert!(e.downcast_ref::<Reported>().is_some());
        assert!(e.downcast_ref::<Broken>().is_some());
        assert_eq!(e.to_string(), "no");
        let e = anyhow::anyhow!("x").context(Reported("x".into()));
        assert!(e.downcast_ref::<Broken>().is_none());
    }

    #[test]
    fn old_gallery_counts_good_distinct_shots() {
        use crate::select::Candidate;
        let shot = |id: usize, women: u32, clip: Vec<f32>, dialogue_box: bool| Candidate {
            id, t: id as f32 * 1000.0, rated: true, women, men: 0, kind: "character".into(), framing: None,
            dialogue_box, text_heavy: false, minor_risk: false, tags: Default::default(), place: None,
            local_woman: women > 0, local_child: false, close_up: false, art: 0.5, cg: false,
            clean: !dialogue_box, blurry: false, pixelated: false, who: Vec::new(), clip, seg: None,
        };
        let a = vec![1.0, 0.0];
        let b = vec![0.0, 1.0];
        let old = super::count_good(&[
            shot(0, 1, a.clone(), false),
            shot(1, 1, a.clone(), false), // the same scene again
            shot(2, 1, b.clone(), false),
            shot(3, 0, vec![0.7, 0.7], false), // nobody
            shot(4, 1, vec![-1.0, 0.0], true), // a dialogue box
        ], &[]);
        assert_eq!((old.total, old.good, old.repeats), (5, 2, 1));
        assert_eq!(old.rejected.values().sum::<u32>(), 2);
        // a shot with the game's black band is not good either
        let old = super::count_good(&[shot(0, 1, a.clone(), false), shot(1, 1, b.clone(), false)], &[true, false]);
        assert_eq!(old.good, 1);
        assert_eq!(old.rejected.get("the game's frame around it"), Some(&1));
    }

    #[test]
    fn fps_ignores_idle_reload_and_dips() {
        use super::{fps_sample, worst_median};
        assert_eq!(fps_sample(100.0, 100.0, 10.0), None); // idle: nothing drawn
        assert_eq!(fps_sample(500.0, 20.0, 10.0), None); // the page reloaded
        assert_eq!(fps_sample(100.0, 400.0, 10.0), Some(30.0));
        // one dip among good samples: not slow
        assert_eq!(worst_median(&[(0, 30.0), (0, 2.0), (0, 31.0)]), Some(30.0));
        // a game with one sample is left out; the slower typical game counts
        assert_eq!(worst_median(&[(0, 30.0), (0, 32.0), (1, 1.0), (2, 10.0), (2, 9.0), (2, 40.0)]), Some(10.0));
        assert_eq!(worst_median(&[]), None);
    }

    #[test]
    fn preview_is_small() {
        let img = image::RgbImage::from_fn(1920, 1080, |x, y| image::Rgb([(x % 256) as u8, (y % 256) as u8, ((x + y) % 256) as u8]));
        let mut full = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut full, 90).encode_image(&img).unwrap();
        let small = super::preview_jpeg(&full);
        let im = image::load_from_memory(&small).unwrap();
        assert_eq!((im.width(), im.height()), (480, 270));
        assert!(small.len() * 5 < full.len(), "{} vs {}", small.len(), full.len());
    }
}
