//! Jev, Claude and play memory, as pghub_scrapper uses them (jev.py, navigator.py,
//! doctor.py, namer.py, screens.py's tester and memory), all through the server's
//! proxy (keys and caps live there).
//!
//! The player asks for help (Helper::unstuck) when its rules find nothing new:
//! 1. memory: a screen this game showed before (a warning, popup, menu) and the click
//!    that got past it, no call;
//! 2. Jev: a quick typed look at the screen, the truth table picks the action;
//! 3. Claude: when Jev is unsure, or its moves go nowhere.
//! What got past a non-story screen is remembered for every machine's next run.

use crate::ai_client::AiClient;
use crate::api::AiCapped;
use crate::player::{Helper, Session};
use crate::shots;
use crate::tab;
use crate::Log;
use base64::Engine as _;
use image::{imageops, DynamicImage};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Mutex;

const YES: f64 = 0.7;
const SEND_W: u32 = 1280;
const SEND_H: u32 = 720;
const MEMORY_SCREENS: &[&str] = &["warning", "popup", "main_menu", "sub_menu", "language", "other"];
const KEYS: &[&str] = &["Enter", "Space", "Escape", "ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight", "z", "x"];

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn jpeg_of(img: &DynamicImage, w: u32, h: u32, quality: u8) -> Vec<u8> {
    let small = img.resize_exact(w, h, imageops::FilterType::Triangle).to_rgb8();
    let mut out = Vec::new();
    let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality);
    let _ = enc.encode_image(&small);
    out
}

/// One action for the screen, in page pixels.
#[derive(Debug, Clone)]
pub struct Action {
    pub screen: String,
    pub action: String,
    pub x: f64,
    pub y: f64,
    pub key: String,
    pub text: String,
    pub target: String,
    pub scene: bool,
    pub error: bool,
    pub by: &'static str,
}

// ------------------------------------------------------------------ Jev (jev.py)

fn screen_kinds() -> Value {
    json!({
        "warning": "A content warning, disclaimer or age check shown before the game.",
        "language": "A screen for picking the game's language.",
        "loading": "A splash, logo or loading screen, or a progress bar.",
        "name_prompt": "A text field asking for the player's or a character's name.",
        "main_menu": "The game's title menu, with New Game / Start, Load, Settings and the like.",
        "sub_menu": "Settings, save or load slots, a gallery, extras or credits.",
        "popup": "A small window over the game: a tutorial, notice or confirmation.",
        "dialogue": "Story art with a text box of narration or a character speaking.",
        "choice": "Story options listed for the player to pick one.",
        "map": "A map, room or city view where the player clicks a place, person or door.",
        "game_scene": "Story art or a game scene with no text box.",
        "other": "A screen that is none of these.",
    })
}

/// (name, Noul question, criteria, Box question): one per kind of button.
fn buttons() -> Vec<(&'static str, &'static str, Value, &'static str)> {
    vec![
        ("adult", "Does `screen` have a button that confirms the player is 18 or older, or accepts the content warning?",
         json!({"true": "A button such as \"I am 18+\", \"Enter\", \"I agree\" or \"Accept\" on a warning or age check.", "false": "No warning on screen, or only buttons that leave, such as \"I am under 18\"."}),
         "Locate the button in `screen` that confirms the player is 18 or older or accepts the content warning."),
        ("start", "Does `screen` have a button that starts a new game?",
         json!({"true": "A button such as New Game, Start, Play or Begin.", "false": "Only Load, Continue from a save, Settings, Gallery or Quit, or no menu."}),
         "Locate the button in `screen` that starts a new game."),
        ("choice", "Does `screen` show story options for the player to pick one?",
         json!({"true": "Two or more lines of story choices, such as answers to a character.", "false": "A single line of dialogue, a menu of settings, or no options."}),
         "Locate the first story option the player can pick in `screen`."),
        ("next", "Does `screen` have a button that moves the game on, such as Next, Continue, OK, Got it, Close or a forward arrow?",
         json!({"true": "A button that closes a notice (such as patch notes or a tutorial) or goes to the next page or step.", "false": "Only Settings, Save, Load, Skip, Auto, Log, Quit, or links to Patreon or Discord."}),
         "Locate the button in `screen` that moves the game on, such as Next, Continue, OK, Got it, Close or a forward arrow."),
        ("skip", "Does `screen` have a Skip button?", json!({"true": "A button labelled Skip.", "false": "No Skip button."}),
         "Locate the Skip button in `screen`."),
        ("place", "Does `screen` show a place, person or door the player can click to go on?",
         json!({"true": "A map, room or city view with spots to click.", "false": "A dialogue, a menu, or a screen with nothing to click in the scene."}),
         "Locate a place, person or door in `screen` that the player can click to go on."),
    ]
}

fn look_questions() -> Value {
    let mut q = json!({
        "screen_kind": {"type": "choice", "instructions": "What kind of game screen is `screen`?", "criteria": screen_kinds()},
        "scene": {"type": "noul", "instructions": "Does `screen` show the game's own art: characters, places or a story picture?",
            "criteria": {"true": "Characters, a place or a story picture fill the screen, even with a dialogue box over them.",
                         "false": "A warning, menu, settings, loading or name screen, a tutorial, a plain text page, a blank or error screen."}},
        "pregame": {"type": "noul", "instructions": "Does `screen` show text shown before the game starts, such as disclaimers, credits or notes from the developer?",
            "criteria": {"true": "A disclaimer, content notes, credits or a message from the developer, before the story begins.", "false": "A character speaking or story narration."}},
        "ending": {"type": "noul", "instructions": "Does `screen` show that the game or this version has ended?",
            "criteria": {"true": "Game over, The End, \"to be continued\", an end-of-version notice or a thank-you-for-playing screen.", "false": "The story is still going: dialogue, a scene, a choice or a menu."}},
        "name_field": {"type": "box", "instructions": "Locate the text field for the player's name in `screen`."},
        "optional": {"type": "noul", "instructions": "Does `screen` ask the player whether to turn on an optional feature or setting, such as loading screens, effects, high quality graphics or a tutorial?",
            "criteria": {"true": "A question such as \"Enable loading screens?\" or \"Turn on effects?\" with buttons to accept or refuse it.",
                         "false": "A content warning or age check, story choices for a character, dialogue, a menu, or a notice with only OK or Continue."}},
        "decline_box": {"type": "box", "instructions": "Locate the button in `screen` that refuses the offered feature or leaves it turned off."},
        "error_shown": {"type": "noul", "instructions": "Does `screen` show an error message, such as a crash, \"failed to load\" or a script error?",
            "criteria": {"true": "Error text: a crash report, a missing file, an exception or a \"something went wrong\" box.", "false": "A normal game screen: story, menu, loading screen or warning."}},
        "progress_shown": {"type": "noul", "instructions": "Does `screen` show a loading progress bar or a loading percentage?",
            "criteria": {"true": "A bar filling up or a number such as 0% or 45% for loading.", "false": "No loading bar or percentage: story art, dialogue, a menu or a warning."}},
    });
    for (k, q_any, crit, where_) in buttons() {
        q[format!("{k}_any")] = json!({"type": "noul", "instructions": q_any, "criteria": crit});
        q[format!("{k}_box")] = json!({"type": "box", "instructions": where_});
    }
    q
}

fn noul(ans: &Value, name: &str) -> f64 {
    ans[name]["noul"].as_f64().unwrap_or(0.0)
}

fn centre(ans: &Value, name: &str, vw: f64, vh: f64) -> Option<(f64, f64)> {
    let b = &ans[name]["box"];
    let (l, r, t, bt) = (b["left"].as_f64()?, b["right"].as_f64()?, b["top"].as_f64()?, b["bottom"].as_f64()?);
    let (x, y) = ((l + r) / 2.0, (t + bt) / 2.0);
    ((0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y)).then(|| (x * vw, y * vh))
}

/// jev.py JevNavigator._action: Jev's judgments in, one action out (None: unsure).
fn truth_table(ans: &Value, decline: Option<(f64, f64)>, vw: f64, vh: f64) -> Option<Action> {
    let mut kind = ans["screen_kind"]["choice"].as_str().unwrap_or("other").to_string();
    let scene = noul(ans, "scene") > YES;
    let pregame = noul(ans, "pregame") > YES;
    let mut have: HashMap<&str, (f64, f64)> = HashMap::new();
    for (k, ..) in buttons() {
        if k == "skip" && !pregame {
            continue; // Skip in a story is the quick menu: never
        }
        if noul(ans, &format!("{k}_any")) > YES {
            if let Some(c) = centre(ans, &format!("{k}_box"), vw, vh) {
                have.insert(k, c);
            }
        }
    }
    if have.contains_key("choice") {
        kind = "choice".into();
    }
    let base = |action: &str, xy: (f64, f64), target: &str| Action {
        screen: kind.clone(),
        action: action.into(),
        x: xy.0,
        y: xy.1,
        key: if action == "key" { "Enter".into() } else { String::new() },
        text: String::new(),
        target: target.into(),
        scene,
        error: noul(ans, "error_shown") > YES,
        by: "jev",
    };
    if let Some(xy) = decline {
        let mut a = base("click", xy, "decline optional feature");
        a.screen = "popup".into();
        return Some(a);
    }
    if kind == "loading" && have.is_empty() {
        return Some(base("wait", (-1.0, -1.0), "loading"));
    }
    if kind == "name_prompt" {
        if let Some(c) = centre(ans, "name_field", vw, vh) {
            let mut a = base("type", c, "name field");
            a.text = crate::js::script("NAME_FOR_PROMPTS").to_string();
            return Some(a);
        }
    }
    if pregame {
        if let Some(c) = have.get("skip") {
            return Some(base("click", *c, "pregame skip button"));
        }
    }
    // a popup over a menu (patch notes, a tutorial) is closed before the menu behind it
    let order: &[&str] = if kind == "popup" { &["adult", "next", "choice", "start"] } else { &["adult", "choice", "start", "next"] };
    for k in order {
        if let Some(c) = have.get(k) {
            return Some(base("click", *c, &format!("{k} button")));
        }
    }
    if kind == "dialogue" || (kind == "game_scene" && scene) {
        return Some(base("key", (-1.0, -1.0), "Enter"));
    }
    if let Some(c) = have.get("place") {
        return Some(base("click", *c, "place button"));
    }
    None
}

// ------------------------------------------------------------------ Claude (navigator.py)

fn look_system() -> String {
    format!(
        r#"You drive a browser game so that its story plays and screenshots of real scenes can be taken. You see the current screen ({SEND_W}x{SEND_H} pixels, origin top left) and the last actions you took with their effect. Answer with the ONE next action.

Goal, in order:
1. Get past what comes before the game: content warnings and disclaimers (confirm / continue / "I am 18+", never "under 18" or "leave"), language pickers (pick English), "click to start", splash and loading screens (wait), name prompts (type a name).
2. On the main menu, start a new game (New Game / Start / Play / Begin). Prefer the latest episode or chapter if the menu offers several.
3. In the game, keep the story moving: advance dialogue (click the text box or press Enter), pick a choice (any sensible option), click "next" / arrows / "continue", close pop-ups and tutorials that block play.
4. On a map or free-roam screen, click a place, person or door that leads to a new scene.

Never click a visual novel's quick-menu buttons (Hide, Skip, Auto, Log, History, Back, Save, Q.Save, Q.Load, Prefs): to advance dialogue click the text box or press Space.
Never: open settings, preferences, load, save, gallery, extras, credits, achievements, patreon / external links, or quit / exit. If one of those screens is open, close it or go back. If your last action did nothing, do something different (another spot, a key).

Actions:
- click: x, y = the centre of the button or spot, in pixels of the {SEND_W}x{SEND_H} image.
- key: one of {}.
- type: a name ("Alex") for a text field; x, y = the centre of that field (it is clicked first, then the text is typed and Enter pressed).
- wait: the screen is loading or animating.
Set unused fields to -1 / "".

You are a game tester: besides the next action, describe the screen.
- scene: true when the screen shows the game's art worth a screenshot for a catalogue: characters, places, story images (a dialogue box over the art is fine). False for warnings, menus, settings, loading, name prompts, popups and tutorials, plain text pages, blank or error screens.
- buttons: every control you can see (buttons, links, choices, arrows, icons), with its centre in pixels of the {SEND_W}x{SEND_H} image and its role: story = moves the game on (start / new game, continue, next, a choice, confirm, "I am 18+", close a tutorial); menu = settings, save, load, gallery, extras, skip / auto toggles; avoid = quit, exit, external links, patreon, "under 18", leave.
- On dialogue or a story scene, the next action is what advances it (usually a click on the text box, or Enter); it will be repeated while the screen keeps changing.
"#,
        KEYS.join(", ")
    )
}

fn look_schema() -> Value {
    let screens = ["warning", "language", "loading", "name_prompt", "main_menu", "sub_menu", "popup", "dialogue", "choice", "map", "game_scene", "other"];
    let mut keys: Vec<&str> = KEYS.to_vec();
    keys.push("");
    json!({
        "type": "object",
        "properties": {
            "screen": {"type": "string", "enum": screens},
            "action": {"type": "string", "enum": ["click", "key", "type", "wait"]},
            "x": {"type": "integer"}, "y": {"type": "integer"},
            "key": {"type": "string", "enum": keys},
            "text": {"type": "string"},
            "target": {"type": "string", "description": "what is clicked or pressed, in a few words"},
            "scene": {"type": "boolean"},
            "buttons": {"type": "array", "items": {"type": "object", "properties": {
                "label": {"type": "string"}, "x": {"type": "integer"}, "y": {"type": "integer"},
                "role": {"type": "string", "enum": ["story", "menu", "avoid"]}},
                "required": ["label", "x", "y", "role"], "additionalProperties": false}},
        },
        "required": ["screen", "action", "x", "y", "key", "text", "target", "scene", "buttons"],
        "additionalProperties": false,
    })
}

/// The text block of a Messages API answer, or None (refusal, cut off).
fn answer_text(resp: &Value) -> Option<String> {
    if resp["stop_reason"].as_str() != Some("end_turn") {
        return None;
    }
    resp["content"].as_array()?.iter().find(|b| b["type"] == "text")?["text"].as_str().map(str::to_string)
}

// ------------------------------------------------------------------ memory

/// A remembered click: screens.py's play_hints rule. Coordinates at (vw, vh).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Rule {
    pub fp: Vec<f32>,
    pub screen: String,
    pub label: String,
    pub x: f64,
    pub y: f64,
    #[serde(default)]
    pub worked: u32,
    #[serde(default)]
    pub failed: u32,
    #[serde(default = "default_vw")]
    pub vw: f64,
    #[serde(default = "default_vh")]
    pub vh: f64,
    /// a related game's rule (GamePlayMemory::related): the game it was learned in
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub from: String,
}

// play_hints saved before sizes were recorded were made at 1920x1080
fn default_vw() -> f64 {
    1920.0
}
fn default_vh() -> f64 {
    1080.0
}

/// A rough grey 32x18 picture of the screen (screens.py coarse), to know a screen seen before.
fn coarse(tiny: &[f32]) -> Vec<f32> {
    tiny.chunks_exact(3).map(|p| (p[0] + p[1] + p[2]) / 3.0).collect()
}

fn mem_key(fp: &[f32]) -> String {
    fp.iter().map(|v| format!("{:02x}", ((v / 8.0).round() as i8) as u8)).collect()
}

// ------------------------------------------------------------------ the tester

pub struct Tester {
    ai: std::sync::Arc<AiClient>,
    log: Log,
    run_id: AtomicU32,
    game_id: u64,
    history: Mutex<Vec<String>>,
    rules: Mutex<HashMap<String, Rule>>,
    /// clicks that worked in related games (same developer or series), tried after
    /// this game's own; one that works becomes this game's, one that does not is dropped
    related: Mutex<Vec<Rule>>,
    /// the related rule recall just gave, to drop it when it did nothing
    tried_related: Mutex<Option<usize>>,
    forget: Mutex<Vec<String>>,
    dirty: AtomicBool,
    jev_still: AtomicU32,
    jev_spots: Mutex<HashMap<String, u32>>,
    /// "screen kind:key" -> times Jev's key did nothing (2: not taken again this run)
    jev_dead_keys: Mutex<HashMap<String, u32>>,
    jev_off: AtomicBool,
    claude_off: AtomicBool,
    pub jev_calls: AtomicU32,
    pub claude_calls: AtomicU32,
    pub use_jev: bool,
    pub use_claude: bool,
}

impl Tester {
    pub fn new(ai: std::sync::Arc<AiClient>, game_id: u64, memory: &Map<String, Value>, related: &Map<String, Value>, log: Log) -> Self {
        let rules: HashMap<String, Rule> = memory.iter().filter_map(|(k, v)| Some((k.clone(), serde_json::from_value(v.clone()).ok()?))).collect();
        if !rules.is_empty() {
            log(format!("[memory] {} screens remembered from earlier runs", rules.len()));
        }
        let related: Vec<Rule> = related.values().filter_map(|v| serde_json::from_value(v.clone()).ok()).collect();
        if !related.is_empty() {
            let mut from: Vec<&str> = related.iter().map(|r| r.from.as_str()).collect();
            from.sort();
            from.dedup();
            log(format!("[memory] {} clicks from {} related games ({})", related.len(), from.len(), from.iter().take(3).copied().collect::<Vec<_>>().join(", ")));
        }
        Tester {
            ai,
            log,
            run_id: AtomicU32::new(0),
            game_id,
            history: Mutex::default(),
            rules: Mutex::new(rules),
            related: Mutex::new(related),
            tried_related: Mutex::default(),
            forget: Mutex::default(),
            dirty: AtomicBool::new(false),
            jev_still: AtomicU32::new(0),
            jev_spots: Mutex::default(),
            jev_dead_keys: Mutex::default(),
            jev_off: AtomicBool::new(false),
            claude_off: AtomicBool::new(false),
            jev_calls: AtomicU32::new(0),
            claude_calls: AtomicU32::new(0),
            use_jev: true,
            use_claude: true,
        }
    }

    pub fn set_run(&self, run_id: u64) {
        self.run_id.store(run_id as u32, Ordering::Relaxed);
    }

    fn run(&self) -> Option<u64> {
        Some(self.run_id.load(Ordering::Relaxed) as u64).filter(|r| *r > 0)
    }

    fn capped(&self, e: &anyhow::Error, who: &str) -> bool {
        if e.downcast_ref::<crate::ai_client::AiAccount>().is_some() {
            (self.log)(format!("[ai] {e:#}: rules only from here"));
            self.claude_off.store(true, Ordering::Relaxed);
            return true;
        }
        if e.downcast_ref::<AiCapped>().is_some() {
            (self.log)(format!("[ai] {e}: rules only from here"));
            if who == "jev" {
                self.jev_off.store(true, Ordering::Relaxed);
            } else {
                self.claude_off.store(true, Ordering::Relaxed);
            }
            return true;
        }
        false
    }

    async fn jev_look(&self, img: &DynamicImage, vw: f64, vh: f64) -> Option<Action> {
        if !self.use_jev || self.jev_off.load(Ordering::Relaxed) {
            return None;
        }
        self.jev_calls.fetch_add(1, Ordering::Relaxed);
        let reference = format!("screen-{}", self.jev_calls.load(Ordering::Relaxed));
        let body = json!({
            "run_id": self.run(), "game_id": self.game_id, "purpose": "look",
            "state": { "screen": reference },
            "questions": look_questions(),
            "assets": { reference.clone(): { "type": "image", "format": "jpg", "data_base64": b64(&jpeg_of(img, SEND_W, SEND_H, 80)) } },
        });
        let ans = match self.ai.jev(body).await {
            Ok((a, via)) => {
                if via == "direct" && self.jev_calls.load(Ordering::Relaxed) == 1 {
                    (self.log)("[jev] calling Jev directly with this computer's key".into());
                }
                a
            }
            Err(e) => {
                if !self.capped(&e, "jev") {
                    if e.to_string().contains("not set up") {
                        (self.log)("[ai] Jev off: the server has no key (TYPESAFE_API_KEY in its .env)".into());
                        self.jev_off.store(true, Ordering::Relaxed);
                    } else {
                        (self.log)(format!("[jev] failed: {e}"));
                        if e.to_string().contains("503") || e.to_string().contains("401") {
                            self.jev_off.store(true, Ordering::Relaxed);
                        }
                    }
                }
                return None;
            }
        };
        let decline = if noul(&ans, "optional") > YES { self.decline(img, &ans, vw, vh).await } else { None };
        truth_table(&ans, decline, vw, vh)
    }

    /// Where the button refusing an offered feature is. Jev's Box tends to cover both
    /// buttons of a yes/no pair: a wide (or tall) box is cut in two and Jev picks the half.
    async fn decline(&self, img: &DynamicImage, ans: &Value, vw: f64, vh: f64) -> Option<(f64, f64)> {
        let b = &ans["decline_box"]["box"];
        let (l, r, t, bt) = (b["left"].as_f64()?, b["right"].as_f64()?, b["top"].as_f64()?, b["bottom"].as_f64()?);
        let ratio = ((r - l) * vw) / (((bt - t) * vh).max(1.0));
        if ratio > 1.2 && ratio < 3.0 {
            return centre(ans, "decline_box", vw, vh);
        }
        let (w, h) = (img.width() as f64, img.height() as f64);
        let (lx, ty, rx, by) = (l * w, t * h, r * w, bt * h);
        let parts = if ratio >= 3.0 {
            [("first_part", (lx, ty, (lx + rx) / 2.0, by)), ("second_part", ((lx + rx) / 2.0, ty, rx, by))]
        } else {
            [("first_part", (lx, ty, rx, (ty + by) / 2.0)), ("second_part", (lx, (ty + by) / 2.0, rx, by))]
        };
        let (mut assets, mut crit) = (Map::new(), Map::new());
        for (i, (name, (a, b2, c, d))) in parts.iter().enumerate() {
            let crop = img.crop_imm(*a as u32, *b2 as u32, (c - a).max(1.0) as u32, (d - b2).max(1.0) as u32);
            let k = (300.0 / crop.width().min(crop.height()).max(1) as f64).max(1.0);
            let tile = crop.resize((crop.width() as f64 * k) as u32 + 1, (crop.height() as f64 * k) as u32 + 1, imageops::FilterType::Triangle);
            let reference = format!("part-{i}");
            assets.insert(reference.clone(), json!({"type": "image", "format": "jpg", "data_base64": b64(&jpeg_of(&tile, tile.width().min(1568), tile.height().min(1568), 90))}));
            crit.insert(name.to_string(), json!(format!("This part of the popup: {reference}")));
        }
        assets.insert("screen-d".into(), json!({"type": "image", "format": "jpg", "data_base64": b64(&jpeg_of(img, SEND_W, SEND_H, 80))}));
        self.jev_calls.fetch_add(1, Ordering::Relaxed);
        let (a, _) = self
            .ai
            .jev(json!({
                "run_id": self.run(), "game_id": self.game_id, "purpose": "decline",
                "state": {"screen": "screen-d"},
                "questions": {"which": {"type": "choice", "criteria": crit, "instructions": "The popup in `screen` offers to turn on a feature. Which part shows the button that refuses it?"}},
                "assets": assets,
            }))
            .await
            .ok()?;
        let pick = a["which"]["choice"].as_str()?;
        let (_, (a1, b1, c1, d1)) = parts.iter().find(|(n, _)| *n == pick)?;
        Some(((a1 + c1) / 2.0 / w * vw, (b1 + d1) / 2.0 / h * vh))
    }

    async fn claude_look(&self, img: &DynamicImage, situation: &str, vw: f64, vh: f64, purpose: &str) -> Option<Action> {
        if !self.use_claude || self.claude_off.load(Ordering::Relaxed) {
            return None;
        }
        self.claude_calls.fetch_add(1, Ordering::Relaxed);
        let past = {
            let h = self.history.lock().unwrap();
            let tail: Vec<String> = h.iter().rev().take(5).rev().cloned().collect();
            if tail.is_empty() { "(none yet)".to_string() } else { tail.join("\n") }
        };
        let request = json!({
            "max_tokens": 1500,
            "system": look_system(),
            "messages": [{"role": "user", "content": [
                {"type": "image", "source": {"type": "base64", "media_type": "image/jpeg", "data": b64(&jpeg_of(img, SEND_W, SEND_H, 80))}},
                {"type": "text", "text": format!("Situation: {situation}\nYour last actions:\n{past}\nWhat is the next action?")},
            ]}],
            "output_config": {"effort": "low", "format": {"type": "json_schema", "schema": look_schema()}},
            "betas": ["server-side-fallback-2026-07-01"],
            "fallbacks": "default",
        });
        let resp = match self.ai.claude(self.run(), purpose, request, std::time::Duration::from_secs(60)).await {
            Ok((r, via)) => {
                if via == "direct" && self.claude_calls.load(Ordering::Relaxed) == 1 {
                    (self.log)("[claude] calling Claude directly with this computer's key".into());
                }
                r
            }
            Err(e) => {
                if !self.capped(&e, "claude") {
                    if e.to_string().contains("not set up") {
                        (self.log)("[ai] Claude off: the server has no key (SCREENS_CLAUDE_API_KEY in its .env)".into());
                    } else {
                        (self.log)(format!("[claude] failed: {e}"));
                    }
                    if e.to_string().contains("503") {
                        self.claude_off.store(true, Ordering::Relaxed);
                    }
                }
                return None;
            }
        };
        if resp["stop_reason"] == "refusal" {
            self.claude_off.store(true, Ordering::Relaxed);
            return None;
        }
        let a: Value = serde_json::from_str(&answer_text(&resp)?).ok()?;
        let (x, y) = (a["x"].as_f64().unwrap_or(-1.0), a["y"].as_f64().unwrap_or(-1.0));
        let inside = (0.0..=SEND_W as f64).contains(&x) && (0.0..=SEND_H as f64).contains(&y);
        if a["action"] == "click" && !inside {
            return None;
        }
        Some(Action {
            screen: a["screen"].as_str().unwrap_or("other").into(),
            action: a["action"].as_str().unwrap_or("wait").into(),
            x: if inside { x * vw / SEND_W as f64 } else { -1.0 },
            y: if inside { y * vh / SEND_H as f64 } else { -1.0 },
            key: a["key"].as_str().unwrap_or("").into(),
            text: a["text"].as_str().unwrap_or("").into(),
            target: a["target"].as_str().unwrap_or("").into(),
            scene: a["scene"].as_bool().unwrap_or(false),
            error: false,
            by: "claude",
        })
    }

    /// navigator.HybridNav: Jev first; Claude when Jev is unsure, two Jev moves in a row
    /// changed nothing, or the same Jev click comes a third time.
    async fn look(&self, img: &DynamicImage, situation: &str, vw: f64, vh: f64) -> Option<Action> {
        if self.jev_still.load(Ordering::Relaxed) < 2 {
            if let Some(a) = self.jev_look(img, vw, vh).await {
                let mut ok = true;
                if a.action == "click" {
                    let spot = format!("{}@{},{}", a.screen, (a.x / 100.0).round(), (a.y / 100.0).round());
                    let mut spots = self.jev_spots.lock().unwrap();
                    let n = spots.entry(spot).or_insert(0);
                    *n += 1;
                    ok = *n <= 2;
                }
                // a key that did nothing twice on this kind of screen (Cummy Bender: "dialogue:
                // key Enter" 5 times, nothing): Claude looks instead
                if a.action == "key" && self.jev_dead_keys.lock().unwrap().get(&format!("{}:{}", a.screen, a.key)).copied().unwrap_or(0) >= 2 {
                    (self.log)(format!("[jev] {}: {} did nothing twice here: asking Claude", a.screen, a.key));
                    ok = false;
                }
                if ok {
                    return Some(a);
                }
            }
        }
        self.jev_still.store(0, Ordering::Relaxed);
        self.claude_look(img, situation, vw, vh, "look").await
    }

    /// Do one action; true if the screen changed.
    async fn act(&self, s: &Session, a: &Action) -> bool {
        let before = s.tiny().await;
        match a.action.as_str() {
            "click" => s.tab.tap(a.x, a.y).await,
            "key" => {
                let k = match a.key.as_str() {
                    "Space" => &tab::SPACE,
                    "Escape" => &tab::ESCAPE,
                    "ArrowUp" => &tab::ARROWS[0],
                    "ArrowDown" => &tab::ARROWS[1],
                    "ArrowLeft" => &tab::ARROWS[2],
                    "ArrowRight" => &tab::ARROWS[3],
                    _ => &tab::ENTER,
                };
                s.tab.press(k).await
            }
            "type" => {
                if a.x >= 0.0 {
                    s.tab.tap(a.x, a.y).await;
                }
                let text = if a.text.is_empty() { crate::js::script("NAME_FOR_PROMPTS").to_string() } else { a.text.chars().take(30).collect() };
                s.tab.type_text(&text).await;
                s.tab.press(&tab::ENTER).await;
            }
            _ => {}
        }
        let min = if a.action == "type" { 0.8 } else { 1.2 };
        s.wait_change(&before, if a.action == "wait" { 4.0 } else { 3.0 }, min, 350).await
    }

    fn note(&self, a: &Action, changed: bool) {
        let what = match a.action.as_str() {
            "click" => format!("clicked {:?} at ({:.0},{:.0})", a.target, a.x, a.y),
            "key" => format!("pressed {}", a.key),
            "type" => format!("typed {:?}", a.text),
            _ => "waited".into(),
        };
        let outcome = if changed { "the screen changed" } else { "nothing changed" };
        self.history.lock().unwrap().push(format!("{}: {what} ({}) -> {outcome}", a.screen, a.by));
        if a.by == "jev" {
            if changed {
                self.jev_still.store(0, Ordering::Relaxed);
            } else {
                self.jev_still.fetch_add(1, Ordering::Relaxed);
                if a.action == "key" {
                    *self.jev_dead_keys.lock().unwrap().entry(format!("{}:{}", a.screen, a.key)).or_insert(0) += 1;
                }
            }
        }
    }

    /// screens.py remember: what got past a warning, popup or menu, for the next run.
    fn remember(&self, cur: &[f32], a: &Action, changed: bool, vw: f64, vh: f64) {
        if !MEMORY_SCREENS.contains(&a.screen.as_str()) || a.action != "click" {
            return;
        }
        let mut rules = self.rules.lock().unwrap();
        let found = rules.iter().find(|(_, r)| r.label == a.target && shots::mean_diff(&r.fp, cur) < 5.0).map(|(k, _)| k.clone());
        let key = match found {
            Some(k) => k,
            None => {
                if !changed {
                    return;
                }
                let k = mem_key(cur);
                rules.insert(k.clone(), Rule { fp: cur.iter().map(|v| v.round()).collect(), screen: a.screen.clone(), label: a.target.clone(), x: a.x.round(), y: a.y.round(), worked: 0, failed: 0, vw, vh, from: String::new() });
                k
            }
        };
        if let Some(r) = rules.get_mut(&key) {
            if changed {
                r.worked += 1;
            } else {
                r.failed += 1;
                if r.failed >= 2 && r.failed > r.worked {
                    rules.remove(&key);
                    self.forget.lock().unwrap().push(key);
                }
            }
        }
        self.dirty.store(true, Ordering::Relaxed);
    }

    /// A remembered click for this screen (scaled to the current view), no call.
    fn recall(&self, cur: &[f32], vw: f64, vh: f64) -> Option<Action> {
        *self.tried_related.lock().unwrap() = None;
        let rules = self.rules.lock().unwrap();
        let own = rules.values().filter(|r| !(r.failed >= 2 && r.failed >= r.worked)).find(|r| shots::mean_diff(&r.fp, cur) < 5.0);
        let related = self.related.lock().unwrap();
        let (r, by) = match own {
            Some(r) => (r, "memory"),
            None => {
                let (i, r) = related.iter().enumerate().find(|(_, r)| shots::mean_diff(&r.fp, cur) < 5.0)?;
                *self.tried_related.lock().unwrap() = Some(i);
                (self.log)(format!("[memory] a click learned in {}", r.from));
                (r, "related")
            }
        };
        Some(Action {
            screen: r.screen.clone(),
            action: "click".into(),
            x: r.x * vw / r.vw,
            y: r.y * vh / r.vh,
            key: String::new(),
            text: String::new(),
            target: r.label.clone(),
            scene: false,
            error: false,
            by,
        })
    }

    /// What this run learned, to the server (merged with every machine's).
    pub async fn save_memory(&self) {
        if !self.dirty.swap(false, Ordering::Relaxed) {
            return;
        }
        let rules: Map<String, Value> = self.rules.lock().unwrap().iter().map(|(k, r)| (k.clone(), serde_json::to_value(r).unwrap())).collect();
        let forget = std::mem::take(&mut *self.forget.lock().unwrap());
        if let Err(e) = self.ai.api().put_memory(self.game_id, Value::Object(rules), forget).await {
            (self.log)(format!("[memory] not saved: {e}"));
        }
    }

    /// The doctor (doctor.py): a run kept too few shots. One Claude look at where it
    /// ended, with what went wrong; its click goes to memory so the replay uses it.
    pub async fn doctor(&self, s: &Session, evidence: &str) -> bool {
        let Ok(g) = s.tab.grab(None, 85, None).await else { return false };
        let situation = format!(
            "The automatic player got stuck on this screen and kept too few screenshots. What went wrong: {evidence}. Give the one action that gets the game past this screen to its story."
        );
        // its own purpose in screen_ai_calls (it was counted as a "look")
        let Some(a) = self.claude_look(&g.image, &situation, s.vw, s.vh, "doctor").await else { return false };
        (self.log)(format!("[doctor] {}: {} {}", a.screen, a.action, a.target));
        let cur = s.tiny().await.map(|t| coarse(&t));
        let changed = self.act(s, &a).await;
        if let Some(c) = cur {
            let mut a2 = a.clone();
            if !MEMORY_SCREENS.contains(&a2.screen.as_str()) {
                a2.screen = "other".into();
            }
            self.remember(&c, &a2, changed, s.vw, s.vh);
        }
        changed
    }
}

#[async_trait::async_trait]
impl Helper for Tester {
    async fn unstuck(&self, s: &mut Session) -> bool {
        let Some(tiny) = s.tiny().await else { return false };
        let cur = coarse(&tiny);
        let (vw, vh) = (s.vw, s.vh);
        let a = match self.recall(&cur, vw, vh) {
            Some(a) => Some(a),
            None => {
                let Ok(g) = s.tab.grab(None, 80, None).await else { return false };
                self.look(&g.image, "Play the game like a tester and reach its story scenes. Your last moves did not show anything new.", vw, vh).await
            }
        };
        let Some(a) = a else { return false };
        (self.log)(format!("[{}] {}: {} {}", a.by, a.screen, a.action, a.target));
        if a.error {
            (self.log)("[jev] an error is on screen".to_string());
        }
        let changed = self.act(s, &a).await;
        self.note(&a, changed);
        // a related game's click that did nothing here is not tried again (one that worked
        // is remembered below as this game's own)
        if let Some(i) = self.tried_related.lock().unwrap().take() {
            if !changed {
                self.related.lock().unwrap().remove(i);
            }
        }
        self.remember(&cur, &a, changed, vw, vh);
        if changed && a.scene {
            let _ = s.snap().await;
        }
        changed
    }
}

// ------------------------------------------------------------------ the namer (namer.py)

const NAMER_SYSTEM: &str = r#"Review screenshots from adult web games for a game catalogue gallery. Return three fields for each image: scene, reason and alt.

scene = true: An actual game view showing characters, action, artwork, locations, maps or rooms, including sexual activity. Dialogue boxes and some interface elements are fine when the game view is still the main content.

scene = false: Any image with an error message on it, even small and over game art ("Error", "Failed to load: img/...", an exception or traceback, a missing-image box). Also images mainly showing warnings, disclaimers, fake crashes, menus, settings, save/load screens, credits, support pages, character stat/profile cards, quest logs, loading screens, title logos, or blank/broken frames.

reason: A few words explaining the decision.

alt: For accepted images, write a natural description of 4–6 words. For rejected images, leave this empty.

Follow these rules:

• Prioritise what is happening at that point in the game: the action, interaction or relevant location.
• Use visible dialogue, objectives and location labels to understand the context. Only include character names, levels or missions when clearly shown or supplied alongside the image. Never guess.
• When the context is unclear, describe the visible action or setting. Don’t force a mission or level into every description.
• Use plain, everyday words. Don’t use “embracing”, “intimate” or “together” as vague substitutes for an action. Only describe hugging when they are actually hugging.
• Leave out clothing, art styles and background props unless they help explain the main subject or action. When nobody is visible, describe the location.
• Never use the game’s name or these words: gameplay, game, screenshot, scene, porn, pornographic, sex, sexual, XXX, adult, adult content, NSFW.
• No keyword stuffing, invented story details or forced differences between similar images.
• Capitalise the first letter. No full stop. Count the words: never more than six.

Writing the alt texts as a set (they become the gallery's alt text and, lowercase and hyphen-separated, its file names, so they must read naturally and not look spammy):

• Keep each description to 4–6 words. Prioritise the action, interaction or situation shown in the game.
• Vary the opening naturally. Avoid starting every description with “Woman”, “Man” or “Girl”. Use those words when they add useful information, rather than making them the default subject. Do not simply replace them with synonyms. For example, “Man helping woman stretch her leg” becomes “Assisted leg stretch on mat”.
• Use visible dialogue, objectives and location labels to understand what is happening. Include character names, missions or levels only when confirmed by the screenshot or supplied context.
• Compare descriptions across the gallery. Focus on genuine differences between screenshots and avoid repeating the same description with slightly different wording. Never invent actions or story details just to create variety.

Examples, only when supported by the image:
Choosing dialogue during office meeting
Fighting guards inside the warehouse
Woman sitting on office desk
City street with hospital entrance
"#;

const BANNED: &[&str] = &["gameplay", "game", "screenshot", "scene", "porn", "pornographic", "sex", "sexual", "xxx", "adult", "nsfw"];

/// namer.tidy_alt + alt_problem: plain words, 6 at most, no banned words, or None.
pub fn tidy_alt(text: &str, title: &str) -> Option<String> {
    let t = text.trim().trim_end_matches('.').replace(['"', '“', '”'], "");
    let words: Vec<&str> = t.split_whitespace().take(6).collect();
    if words.len() < 3 {
        return None;
    }
    let lower = words.join(" ").to_lowercase();
    if words.iter().any(|w| BANNED.contains(&w.to_lowercase().trim_matches(|c: char| !c.is_alphanumeric()))) {
        return None;
    }
    if !title.is_empty() && lower.contains(&title.to_lowercase()) {
        return None;
    }
    let mut out = words.join(" ");
    if let Some(f) = out.get(0..1) {
        out = f.to_uppercase() + &out[1..];
    }
    Some(out)
}

/// The namer's verdict per kept shot (same order): None = not a scene (drop it).
pub async fn review_shots(ai: &AiClient, run_id: Option<u64>, title: &str, jpegs: &[Vec<u8>], log: &Log) -> Option<Vec<Option<String>>> {
    if jpegs.is_empty() {
        return Some(vec![]);
    }
    let mut content = Vec::new();
    for (i, j) in jpegs.iter().enumerate() {
        let img = image::load_from_memory(j).ok()?;
        let w = img.width().min(1024);
        let h = (img.height() as f64 * w as f64 / img.width() as f64).round() as u32;
        content.push(json!({"type": "text", "text": format!("Image {}:", i + 1)}));
        content.push(json!({"type": "image", "source": {"type": "base64", "media_type": "image/jpeg", "data": b64(&jpeg_of(&img, w, h, 80))}}));
    }
    let about = if title.is_empty() { String::new() } else { format!(" from the game \"{title}\" (never use its name)") };
    content.push(json!({"type": "text", "text": format!("Review each of these {} screenshots{about}. Look at them all first: they form one gallery, so write the alt texts as a set.", jpegs.len())}));
    let schema = json!({"type": "object", "properties": {"images": {"type": "array", "items": {"type": "object", "properties": {
        "image": {"type": "integer", "description": "the image's number"}, "scene": {"type": "boolean"}, "reason": {"type": "string"},
        "alt": {"type": "string", "description": "4-6 words; empty when scene is false"}},
        "required": ["image", "scene", "reason", "alt"], "additionalProperties": false}}},
        "required": ["images"], "additionalProperties": false});
    let request = json!({
        "max_tokens": 8000, "system": NAMER_SYSTEM,
        "messages": [{"role": "user", "content": content}],
        "output_config": {"effort": "medium", "format": {"type": "json_schema", "schema": schema}},
        "betas": ["server-side-fallback-2026-07-01"], "fallbacks": "default",
    });
    let resp = match ai.claude(run_id, "namer", request, std::time::Duration::from_secs(180)).await {
        Ok((r, _)) => r,
        Err(e) => {
            log(format!("[namer] skipped: {e}"));
            return None;
        }
    };
    let Some(text) = answer_text(&resp) else {
        log(format!("[namer] no usable answer ({})", resp["stop_reason"]));
        return None;
    };
    let parsed: Value = serde_json::from_str(&text).ok()?;
    let mut out = vec![Some(String::new()); jpegs.len()];
    for r in parsed["images"].as_array()? {
        let Some(i) = r["image"].as_u64().map(|i| i as usize).filter(|i| *i >= 1 && *i <= jpegs.len()) else { continue };
        out[i - 1] = if r["scene"].as_bool() == Some(false) {
            log(format!("[namer] #{i} dropped: {}", r["reason"].as_str().unwrap_or("")));
            None
        } else {
            Some(tidy_alt(r["alt"].as_str().unwrap_or(""), title).unwrap_or_default())
        };
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ans(kind: &str, pairs: &[(&str, f64)], boxes: &[(&str, [f64; 4])]) -> Value {
        let mut a = json!({ "screen_kind": { "choice": kind } });
        for (k, p) in pairs {
            a[*k] = json!({ "noul": p });
        }
        for (k, [l, t, r, b]) in boxes {
            a[*k] = json!({ "box": { "left": l, "top": t, "right": r, "bottom": b } });
        }
        a
    }

    #[test]
    fn a_popup_is_closed_before_the_menu_behind_it() {
        let a = ans("popup", &[("next_any", 0.9), ("start_any", 0.9)], &[("next_box", [0.4, 0.8, 0.5, 0.9]), ("start_box", [0.1, 0.1, 0.2, 0.2])]);
        let act = truth_table(&a, None, 1280.0, 720.0).unwrap();
        assert_eq!(act.target, "next button");
        assert!((act.x - 576.0).abs() < 1.0 && (act.y - 612.0).abs() < 1.0);
    }

    #[test]
    fn dialogue_is_advanced_with_enter_and_unsure_is_none() {
        let a = ans("dialogue", &[], &[]);
        assert_eq!(truth_table(&a, None, 1280.0, 720.0).unwrap().action, "key");
        assert!(truth_table(&ans("other", &[], &[]), None, 1280.0, 720.0).is_none());
    }

    #[test]
    fn skip_only_before_the_game() {
        let a = ans("dialogue", &[("skip_any", 0.95)], &[("skip_box", [0.9, 0.9, 1.0, 1.0])]);
        assert_eq!(truth_table(&a, None, 1280.0, 720.0).unwrap().action, "key");
        let a = ans("other", &[("skip_any", 0.95), ("pregame", 0.9)], &[("skip_box", [0.9, 0.9, 1.0, 1.0])]);
        assert_eq!(truth_table(&a, None, 1280.0, 720.0).unwrap().target, "pregame skip button");
    }

    #[test]
    fn alt_text_rules() {
        assert_eq!(tidy_alt("woman reading at the cafe counter today again.", "").as_deref(), Some("Woman reading at the cafe counter"));
        assert_eq!(tidy_alt("Sex on the office desk", ""), None);
        assert_eq!(tidy_alt("Dreamland hero waking up", "Dreamland"), None);
        assert_eq!(tidy_alt("Two words", ""), None);
    }

    #[test]
    fn remembered_clicks_scale_to_the_view() {
        let api = crate::api::Api::new("http://localhost", "x").unwrap();
        let ai = std::sync::Arc::new(AiClient::new(api, Default::default()));
        let fp = vec![10.0f32; 576];
        let mut mem = Map::new();
        mem.insert("k".into(), json!({ "fp": fp, "screen": "popup", "label": "next button", "x": 960, "y": 540, "worked": 1, "failed": 0 }));
        let t = Tester::new(ai, 1, &mem, &Map::new(), std::sync::Arc::new(|_| {}));
        let a = t.recall(&fp, 1280.0, 720.0).unwrap();
        assert!((a.x - 640.0).abs() < 0.1 && (a.y - 360.0).abs() < 0.1);
        assert!(t.recall(&vec![200.0f32; 576], 1280.0, 720.0).is_none());
    }

    #[test]
    fn own_clicks_first_then_a_related_game_s() {
        let api = crate::api::Api::new("http://localhost", "x").unwrap();
        let ai = std::sync::Arc::new(AiClient::new(api, Default::default()));
        let (a_fp, b_fp) = (vec![10.0f32; 576], vec![120.0f32; 576]);
        let mut own = Map::new();
        own.insert("k".into(), json!({ "fp": a_fp, "screen": "popup", "label": "own", "x": 100, "y": 100, "worked": 1 }));
        let mut related = Map::new();
        related.insert("9:a".into(), json!({ "fp": a_fp, "screen": "popup", "label": "theirs", "x": 5, "y": 5, "worked": 4, "from": "Game S1" }));
        related.insert("9:b".into(), json!({ "fp": b_fp, "screen": "warning", "label": "adult button", "x": 960, "y": 540, "worked": 2, "from": "Game S1" }));
        let t = Tester::new(ai, 1, &own, &related, std::sync::Arc::new(|_| {}));
        assert_eq!(t.recall(&a_fp, 1920.0, 1080.0).unwrap().target, "own");
        let r = t.recall(&b_fp, 1920.0, 1080.0).unwrap();
        assert_eq!((r.target.as_str(), r.by), ("adult button", "related"));
        assert!(t.tried_related.lock().unwrap().is_some());
        assert!(t.recall(&vec![250.0f32; 576], 1920.0, 1080.0).is_none());
    }
}
