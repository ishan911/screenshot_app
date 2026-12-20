//! Ren'Py through its web build's `renpy_exec` bridge (session.js "Ren'Py bridge",
//! screens.py L791-990): what is on screen, its buttons with their actions, and
//! dialogue read from the engine instead of pixels.

use super::{is_truthy, ms, now, stop, strip_tags, words, Session, R};
use crate::js;
use crate::tab;
use serde_json::Value;
use std::collections::HashSet;
use std::time::Duration;

/// Where the story is (the current statement) and what is shown on the master layer.
/// No comprehensions: renpy_exec may run with separate locals.
pub(crate) const RENPY_SIG: &str = r#"
import renpy
ctx = renpy.game.context()
names = []
for e in ctx.scene_lists.layers.get("master", []):
    if e.name is not None:
        s = ""
        for x in e.name:
            s = s + str(x) + " "
        names.append(s.strip())
result = [repr(ctx.current), "|".join(names)]
"#;

/// Is the game waiting on a name: renpy.input(), or a screen of its own (Reunion:
/// call_screen("name_entry"))? Read off the current statement.
const INPUT_UP: &str = r#"
import renpy
result = False
try:
    node = renpy.game.script.lookup(renpy.game.context().current)
    code = getattr(node, "code", None)
    src = getattr(code, "source", "") or ""
    result = "input(" in src or ("call_screen(" in src and ("name" in src or "input" in src))
except Exception:
    result = False
"#;

/// After H: are the windows hidden (the game's hide_windows sets this), or is no
/// window up at all (nothing to hide)?
pub(crate) const RENPY_UI_HIDDEN: &str = r#"
import renpy
up = False
for n in ("say", "nvl"):
    if renpy.exports.get_screen(n) is not None:
        up = True
result = bool(getattr(renpy.store, "_windows_hidden", False)) or not up
"#;

const SCREENS_UP: &str = r#"
import renpy
result = []
for n in ("say", "nvl", "choice", "main_menu", "input", "confirm"):
    if renpy.exports.get_screen(n) is not None:
        result.append(n)
"#;

/// Buttons that are the game's HUD, not its story (see pick_button).
const HUD_WORDS: &[&str] = &[
    "cheat", "cheats", "memories", "memory", "replay", "replays", "gallery", "skip", "hide", "credits", "achievements",
    "walkthrough", "mod", "settings", "options",
];

const MENUS: &[&str] = &["preferences", "save", "load", "history", "help", "about", "game_menu", "navigation"];

/// One clickable thing Ren'Py reported, placed on the page.
#[derive(Clone, Debug)]
pub struct Focus {
    pub screen: String,
    pub actions: Vec<String>,
    pub text: String,
    pub hx: f64,
    pub hy: f64,
    pub cx: f64,
    pub cy: f64,
}

pub struct RState {
    pub screens: Vec<String>,
    pub focus: Vec<Focus>,
    pub main_menu: bool,
}

fn strs(v: &Value) -> Vec<String> {
    v.as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default()
}

/// Ren'Py's own skip mode, unseen text and past choices too (a skip stretch of a later
/// segment: it was normal play with the shots off and reached 36 lines a stretch, the
/// median; skip mode runs the story at the engine's speed and stops at menus). Games
/// that turn skipping off for themselves get it back. The seen-statement count measures
/// how far it went.
pub(crate) const RENPY_SKIP_ON: &str = r#"
import renpy
p = renpy.store._preferences
p.skip_unseen = True
p.skip_after_choices = True
renpy.config.allow_skipping = True
renpy.store._skipping = True
renpy.config.skipping = "slow"
renpy.exports.restart_interaction()
result = len(renpy.game.persistent._seen_ever)
"#;

/// [skipping still on, seen statements, why it may have stopped]
pub(crate) const RENPY_SKIP_STATE: &str = r#"
import renpy
p = renpy.game.preferences
why = "screens:" + ",".join([n for n in ("say", "nvl", "choice", "input", "confirm") if renpy.exports.get_screen(n) is not None])
why = why + " skip_unseen=" + str(p.skip_unseen) + " _skipping=" + str(getattr(renpy.store, "_skipping", None)) + " allow=" + str(renpy.config.allow_skipping) + " seen_now=" + str(renpy.exports.is_seen(ever=True))
result = [bool(renpy.config.skipping), len(renpy.game.persistent._seen_ever), why]
"#;

pub(crate) const RENPY_SKIP_OFF: &str = r#"
import renpy
renpy.config.skipping = None
renpy.exports.restart_interaction()
result = True
"#;

/// A skip chunk ends after this long, so the play loop looks at the game again.
const SKIP_CHUNK_SECS: u64 = 20;

/// Choices that lead out of the scene rather than into it ("Back" was picked 1,222
/// times, "Return" 598, "Leave" 404 in Nov 16 - Dec 15, the first untried option going
/// first): tried after the others.
const RETREAT_WORDS: &[&str] = &["back", "return", "leave", "cancel", "exit", "nevermind", "never", "later", "close", "quit", "no"];

/// A choice or button that retreats (see RETREAT_WORDS).
pub(crate) fn retreats(text: &str) -> bool {
    words(&strip_tags(text)).iter().any(|w| RETREAT_WORDS.contains(&w.as_str()))
}

/// Images a Ren'Py web build is still downloading. Until one arrives Ren'Py draws a
/// blocky low-res stand-in in its place (Altered Destiny: whole shots pixelated, or half
/// of one, in the gallery); an item leaves the queue once the real image is in.
pub const RENPY_PENDING: &str = "import renpy\nw = getattr(renpy, 'webloader', None)\nq = getattr(w, 'queue', None) if w is not None else None\nresult = len(q) if q is not None else 0";

/// Longest wait for those downloads before a shot, ms.
pub const DOWNLOAD_WAIT_MS: u64 = 4000;

impl Session {
    /// In a skip stretch: Ren'Py's own skip mode until it stops (a menu or a screen that
    /// needs us), makes no progress, the stretch ends, or SKIP_CHUNK_SECS. Whether it
    /// got anywhere; the play loop answers what stopped it.
    pub async fn renpy_skip(&mut self) -> R<bool> {
        // only over dialogue: at a choice or a screen of the game's own it stops at once
        // (each try cost ~2 s there), and the play loop's own step is what moves it on
        if !self.renpy_dialogue_up().await {
            return Ok(false);
        }
        let Some(from) = self.rpy(RENPY_SKIP_ON, 3000).await.and_then(|v| v.as_u64()) else { return Ok(false) };
        self.rp_skipping = true;
        let (t0, mut seen, mut still) = (now(), from, 0);
        while self.skipping() && t0.elapsed().as_secs() < SKIP_CHUNK_SECS {
            self.check_time()?;
            ms(400).await;
            let Some(Value::Array(v)) = self.rpy(RENPY_SKIP_STATE, 3000).await else { break };
            let (on, n) = (v.first().and_then(Value::as_bool).unwrap_or(false), v.get(1).and_then(Value::as_u64).unwrap_or(seen));
            if n > seen {
                seen = n;
                still = 0;
                self.moved = now();
                self.new_at = now();
                self.last_progress = now();
                self.tick();
            } else {
                still += 1;
            }
            if !on || still >= 5 {
                let why = v.get(2).and_then(Value::as_str).unwrap_or("").to_string();
                self.say(format!("[skip] stopped ({}): {why}", if on { "no progress" } else { "skipping off" }));
                break;
            }
        }
        let gained = seen - from;
        self.skipped += gained;
        if gained > 0 {
            self.rp_skip_fails = 0;
            self.say(format!("[skip] Ren'Py skip: {gained} statements in {}s", t0.elapsed().as_secs()));
        } else {
            self.rp_skip_fails += 1;
            if self.rp_skip_fails >= 5 {
                self.say("[skip] Ren'Py's skip moves nothing in this game: plain play in the skip stretches");
            }
        }
        Ok(gained > 0)
    }

    /// Ren'Py's skip mode off (before a shot: a skipping screen never settles).
    pub async fn renpy_skip_off(&mut self) {
        if self.rp_skipping {
            self.rp_skipping = false;
            let _ = self.rpy(RENPY_SKIP_OFF, 3000).await;
        }
    }

    /// Before a shot: until the web build's image downloads are in (at most
    /// DOWNLOAD_WAIT_MS), then two drawn frames. Whether it had to wait.
    pub async fn renpy_downloads(&mut self) -> bool {
        let t0 = now();
        let end = t0 + Duration::from_millis(DOWNLOAD_WAIT_MS);
        let mut waited = false;
        loop {
            let n = self.rpy(RENPY_PENDING, 2000).await.and_then(|v| v.as_u64()).unwrap_or(0);
            if n == 0 {
                break;
            }
            if now() >= end {
                self.say(format!("[shot] {n} image(s) still downloading after {} s: shot anyway", DOWNLOAD_WAIT_MS / 1000));
                break;
            }
            waited = true;
            ms(150).await;
        }
        if waited {
            let _ = self.eval(crate::js::TWO_FRAMES_JS).await;
            self.say(format!("[shot] waited {} ms for images still downloading", t0.elapsed().as_millis()));
        }
        waited
    }

    pub async fn rpy(&mut self, code: &str, timeout_ms: u64) -> Option<Value> {
        if !self.bridge {
            return None;
        }
        let expr = format!(
            "window.renpy_exec ? Promise.race([renpy_exec({}), new Promise(r => setTimeout(() => r('__timeout__'), {timeout_ms}))]) : '__nobridge__'",
            serde_json::to_string(code).unwrap()
        );
        let r = self.eval(&expr).await;
        match r.as_ref().and_then(Value::as_str) {
            Some("__nobridge__") => {
                self.say("(no renpy_exec in this build: clicking instead)");
                self.bridge = false;
                None
            }
            Some("__timeout__") => None,
            _ => r,
        }
    }

    pub async fn rstate(&mut self) -> Option<RState> {
        let st = self.rpy(js::script("RENPY_STATE"), 4000).await?;
        st.get("focus")?.as_array()?;
        let bx = self
            .eval("(() => { const c = document.querySelector('canvas'); const r = c.getBoundingClientRect(); return [r.x, r.y, r.width, r.height]; })()")
            .await
            .and_then(|v| v.as_array().map(|a| a.iter().filter_map(Value::as_f64).collect::<Vec<_>>()))
            .filter(|a| a.len() == 4)
            .unwrap_or_else(|| vec![0.0, 0.0, self.vw, self.vh]);
        let (sw, sh) = (st["sw"].as_f64().unwrap_or(1920.0), st["sh"].as_f64().unwrap_or(1080.0));
        let k = (bx[2] / sw).min(bx[3] / sh); // letterboxed inside the canvas
        let (ox, oy) = (bx[0] + (bx[2] - sw * k) / 2.0, bx[1] + (bx[3] - sh * k) / 2.0);
        let focus = st["focus"]
            .as_array()?
            .iter()
            .map(|f| {
                let (hx, hy) = (f["hx"].as_f64().unwrap_or(0.0), f["hy"].as_f64().unwrap_or(0.0));
                Focus {
                    screen: f["screen"].as_str().unwrap_or("").to_string(),
                    actions: strs(&f["actions"]),
                    text: f["text"].as_str().unwrap_or("").to_string(),
                    hx,
                    hy,
                    cx: ox + hx * k,
                    cy: oy + hy * k,
                }
            })
            .collect();
        Some(RState { screens: strs(&st["screens"]), focus, main_menu: is_truthy(&Some(st["main_menu"].clone())) })
    }

    async fn click_focus(&mut self, f: &Focus, why: &str) -> R<()> {
        if why == "start" {
            self.start_at = Some((f.cx, f.cy));
        }
        let label = if !f.text.is_empty() { f.text.clone() } else if !f.actions.is_empty() { f.actions.join("/") } else { f.screen.clone() };
        self.say(format!("[renpy] {why}: {label} @{:.0},{:.0}", f.cx, f.cy));
        self.tap(f.cx, f.cy).await
    }

    fn usable(f: &Focus) -> bool {
        let system = js::words("SYSTEM_SCREENS");
        let bad = js::words("BAD_ACTIONS");
        !system.contains(&f.screen.as_str()) && !f.actions.iter().any(|a| bad.contains(&a.as_str())) && !f.actions.is_empty()
    }

    /// screens.py pick_button, plus: HUD buttons are never pressed, and the least
    /// pressed goes first so two buttons cannot ping-pong for the whole run.
    fn pick_button(&mut self, buttons: &[Focus]) -> Option<Focus> {
        let bad_w = js::words("BAD_WORDS");
        let good_w = js::words("GOOD_WORDS");
        let story_a = js::words("STORY_ACTIONS");
        let bad = |f: &Focus| words(&strip_tags(&f.text)).iter().any(|w| bad_w.contains(&w.as_str()) || HUD_WORDS.contains(&w.as_str()));
        let key = |f: &Focus| {
            let t = strip_tags(&f.text);
            if !t.is_empty() { t } else { format!("{}:{}@{},{}", f.screen, f.actions.join("/"), (f.hx / 50.0).round(), (f.hy / 50.0).round()) }
        };
        let worn = |s: &Self, f: &Focus| *s.btn_clicks.get(&key(f)).unwrap_or(&0);
        let good: Vec<&Focus> = buttons
            .iter()
            .filter(|f| !bad(f) && worn(self, f) < 3 && words(&strip_tags(&f.text)).iter().any(|w| good_w.contains(&w.as_str())))
            .collect();
        let pick = if let Some(g) = good.first() {
            (*g).clone()
        } else {
            let mut ok: Vec<&Focus> = buttons.iter().filter(|f| !bad(f)).collect();
            if ok.is_empty() {
                return None; // only HUD buttons: none is the way on
            }
            // a free-roam screen's Back / Return goes round, not on
            if ok.iter().any(|f| !retreats(&f.text)) {
                ok.retain(|f| !retreats(&f.text));
            }
            let story: Vec<&Focus> = ok.iter().copied().filter(|f| f.actions.iter().any(|a| story_a.contains(&a.as_str()))).collect();
            if !story.is_empty() {
                ok = story;
            }
            self.picks += 1;
            let least = ok.iter().map(|f| worn(self, f)).min().unwrap_or(0);
            let fresh: Vec<&Focus> = ok.into_iter().filter(|f| worn(self, f) == least).collect();
            fresh[self.picks % fresh.len()].clone()
        };
        let k = key(&pick);
        *self.btn_clicks.entry(k).or_insert(0) += 1;
        Some(pick)
    }

    /// One move from what Ren'Py says is on screen. Returns what it did.
    pub async fn renpy_step(&mut self, st: &RState, latest_episode: bool) -> R<&'static str> {
        let name = js::script("NAME_FOR_PROMPTS");
        let (screens, focus) = (&st.screens, &st.focus);
        let has = |n: &str| screens.iter().any(|s| s == n);
        if has("input") {
            self.say(format!("[renpy] name: typed {name}"));
            self.tab.type_text(name).await;
            self.press(&tab::ENTER).await?;
            return Ok("name");
        }
        if has("confirm") {
            if let Some(safe) = focus.iter().find(|f| f.screen == "confirm" && !f.actions.iter().any(|a| a == "Quit" || a == "MainMenu")) {
                self.click_focus(safe, "confirm").await?;
                return Ok("confirm");
            }
        }
        let ch: Vec<Focus> = focus.iter().filter(|f| f.screen == "choice" || f.actions.iter().any(|a| a.contains("Choice"))).cloned().collect();
        if !ch.is_empty() {
            self.picks += 1;
            self.button_streak = 0;
            let mut k = vec!["renpy".to_string()];
            k.extend(ch.iter().map(|f| f.text.clone()));
            let key = serde_json::to_string(&k).unwrap();
            self.checkpoint(key.clone(), ch.len()).await;
            let tried = self.ch_tried.entry(key).or_default();
            // into the scene first: Back / Return / Leave only once the rest were tried
            let pick = ch
                .iter()
                .find(|f| !tried.contains(&f.text) && !retreats(&f.text))
                .or_else(|| ch.iter().find(|f| !tried.contains(&f.text)))
                .cloned()
                .unwrap_or_else(|| ch[self.picks % ch.len()].clone());
            tried.insert(pick.text.clone());
            self.click_focus(&pick, "choice").await?;
            return Ok("choice");
        }
        if st.main_menu {
            // a "Start" into the gallery / replay / extras is not the story (a run once
            // clicked gallery tabs for its whole time)
            let starts: Vec<&Focus> = focus
                .iter()
                .filter(|f| f.actions.iter().any(|a| a == "Start") && !not_story(&f.text))
                .collect();
            if !starts.is_empty() {
                // "Start" and "Start from Ep.30": the latest episode has far more art
                let f = if latest_episode && starts.len() > 1 { starts[starts.len() - 1] } else { starts[0] };
                self.click_focus(f, "start").await?;
                return Ok("start");
            }
            let popup: Vec<Focus> = focus
                .iter()
                .filter(|f| f.screen != "main_menu" && !f.actions.is_empty() && !f.actions.iter().any(|a| a == "Quit" || a == "OpenURL"))
                .cloned()
                .collect();
            // a screen of links only (BloodRiver Saga's Patreon logo, on screen all the
            // time) is no popup: Escape never shut it and the menu went untried
            if focus.iter().any(|f| f.screen != "main_menu" && !f.actions.iter().all(|a| a == "OpenURL")) {
                // a popup over the menu (Reunion's patch notes, which Escape never
                // closes): its own Got it / OK / Close
                let next_words = js::words("NEXT_WORDS");
                let next = popup.iter().find(|f| {
                    let label = format!(" {} ", strip_tags(&f.text).to_lowercase());
                    next_words.iter().any(|w| regex::Regex::new(&format!("[^a-z]{}[^a-z]", regex::escape(w))).map(|r| r.is_match(&label)).unwrap_or(false))
                });
                if let Some(n) = next {
                    self.click_focus(n, "popup").await?;
                    return Ok("back");
                }
                let sig = serde_json::to_string(&popup.iter().map(|f| f.text.clone()).collect::<Vec<_>>()).unwrap();
                let count = {
                    let c = self.popup_escapes.entry(sig).or_insert(0);
                    *c += 1;
                    *c
                };
                if count > 2 && !popup.is_empty() {
                    if let Some(pick) = self.pick_button(&popup) {
                        self.click_focus(&pick, "popup (Escape did nothing)").await?;
                        return Ok("back");
                    }
                }
                let seen: Vec<String> = focus
                    .iter()
                    .filter(|f| f.screen != "main_menu")
                    .map(|f| format!("{}:{}[{}]", f.screen, strip_tags(&f.text), f.actions.join("/")))
                    .collect();
                self.say(&format!("[renpy] a screen over the main menu ({}): Escape", seen.join(", ")));
                self.press(&tab::ESCAPE).await?;
                return Ok("back");
            }
            // a menu of image buttons whose "start" is a ShowMenu (Dreamland): try them
            // in turn, left to right; a settings screen is backed out of below
            let mut menu: Vec<Focus> = focus
                .iter()
                .filter(|f| f.screen == "main_menu" && !f.actions.iter().any(|a| a == "OpenURL" || a == "Quit"))
                .cloned()
                .collect();
            menu.sort_by(|a, b| {
                ((a.hy / 30.0).round() as i64)
                    .cmp(&((b.hy / 30.0).round() as i64))
                    .then(a.hx.partial_cmp(&b.hx).unwrap_or(std::cmp::Ordering::Equal))
            });
            if !menu.is_empty() {
                // every button tried 4 times and none started the story: the run is going
                // round (Ataegina Act 2: ~1,075 "Escape did nothing" lines in 3 runs that
                // each used their whole time)
                if self.menu_tries >= menu.len().max(2) * 4 {
                    self.outcome = Some("loop");
                    return stop(format!("the main menu has no Start and its {} buttons lead nowhere", menu.len()));
                }
                let i = self.menu_tries % menu.len();
                self.menu_tries += 1;
                let before = self.tiny().await;
                self.click_focus(&menu[i], &format!("menu button {} of {} (no Start)", i + 1, menu.len())).await?;
                // let the screen it opens come up before anything else is clicked
                self.wait_change(&before, 3.0, 3.0, 1200).await;
                return Ok("start");
            }
        }
        // a Ren'Py menu screen (Preferences, Load, History...) with no dialogue under it
        if !has("say") && !has("nvl") && !focus.is_empty()
            && focus.iter().all(|f| MENUS.contains(&f.screen.as_str()) || f.screen == "quick_menu")
            && focus.iter().any(|f| MENUS.contains(&f.screen.as_str()))
        {
            self.say("[renpy] a menu screen: back");
            self.press(&tab::ESCAPE).await?;
            return Ok("back");
        }
        if has("say") || has("nvl") {
            self.button_streak = 0;
            return Ok("story");
        }
        let custom: Vec<Focus> = focus.iter().filter(|f| Self::usable(f)).cloned().collect();
        if self.button_streak >= 25 {
            // 25 buttons and no line of story: a menu of the game's own (a gallery,
            // a scene list) that the clicks go round in: back out of it
            self.say("[renpy] 25 buttons without a line of story: back");
            self.button_streak = 0;
            self.press(&tab::ESCAPE).await?;
            return Ok("back");
        }
        if let Some(pick) = if custom.is_empty() { None } else { self.pick_button(&custom) } {
            self.button_streak += 1;
            self.click_focus(&pick, "button").await?;
            return Ok("button");
        }
        if !custom.is_empty() {
            return Ok("story"); // only HUD buttons: the story goes on under them
        }
        if focus.is_empty() && self.rpy(INPUT_UP, 2000).await == Some(Value::Bool(true)) {
            self.say(format!("[renpy] a name prompt of the game's own: typed {name}"));
            self.tab.type_text(name).await;
            self.press(&tab::ENTER).await?;
            return Ok("name");
        }
        if focus.is_empty() {
            self.say(format!("[renpy] nothing to click (screens [{}]): tap the centre", screens.join(",")));
            self.tap(self.vw / 2.0, self.vh / 2.0).await?;
            return Ok("click");
        }
        Ok("story")
    }

    /// Is a line of dialogue up, asked cheaply (RENPY_STATE hit-tests a grid: slow).
    pub async fn say_up(&mut self) -> bool {
        match self.rpy(SCREENS_UP, 2000).await {
            Some(Value::Array(a)) => {
                let s: Vec<&str> = a.iter().filter_map(Value::as_str).collect();
                (s.contains(&"say") || s.contains(&"nvl")) && !s.contains(&"choice")
            }
            _ => true, // no answer: let the pixels decide, as screens.py does
        }
    }

    /// Ren'Py dialogue through the bridge: the current statement says a line moved
    /// on, the master layer's images say the scene changed; pixels only for shots.
    pub async fn burst_renpy(&mut self, cap: u32) -> R<u32> {
        let Some(Value::Array(mut sig)) = self.rpy(RENPY_SIG, 2000).await else {
            return self.burst(cap).await;
        };
        let (mut n, mut still, mut again, mut last_snap) = (0u32, 0, 0, 0u32);
        let t0 = now();
        let mut statements = HashSet::new();
        let mut last_note = t0;
        let mut scene = scene_key(sig.get(1).and_then(|v| v.as_str()).unwrap_or(""));
        while n < cap {
            self.check_time()?;
            if !self.say_up().await {
                break;
            }
            let before = sig.first().cloned().unwrap_or(Value::Null);
            self.press(&tab::ENTER).await?;
            let mut cur: Option<Vec<Value>> = None;
            let end = now() + Duration::from_millis(2500);
            while now() < end {
                ms(60).await;
                if let Some(Value::Array(c)) = self.rpy(RENPY_SIG, 2000).await {
                    let moved = c.first() != Some(&before);
                    cur = Some(c);
                    if moved {
                        break;
                    }
                }
            }
            let Some(c) = cur.filter(|c| c.first() != Some(&before)) else {
                still += 1;
                if still >= 2 {
                    break;
                }
                continue;
            };
            still = 0;
            n += 1;
            sig = c.clone();
            let stmt = c.first().map(|v| v.to_string()).unwrap_or_default();
            if !statements.insert(stmt) {
                again += 1;
                if again >= 3 {
                    self.say(format!("[burst] the dialogue repeats after {n} lines: a loop, stopping"));
                    break;
                }
                continue;
            }
            self.moved = now();
            self.new_at = now();
            self.lines += 1;
            self.tick();
            if now().duration_since(last_note).as_secs() > 30 {
                last_note = now();
                self.say(format!("[burst] {n} lines, {}s (screenshot {} ms avg)", t0.elapsed().as_secs(), self.tab.grab_mean_ms()));
            }
            // a new background or CG, or a character coming or going (not a change of
            // expression: half the shots were the same picture again); a sparse snap
            // every 16 lines catches what the names don't show; a black or white
            // screen (a fade, `scene black`) is never shot
            let sc = scene_key(c.get(1).and_then(|v| v.as_str()).unwrap_or(""));
            if (sc != scene || n - last_snap >= 16) && !blank_scene(&sc) {
                scene = sc;
                last_snap = n;
                // the new picture in place: transitions off, two drawn frames and a little
                // for a game's own motion (was a fixed 300 ms)
                if self.fast_on {
                    ms(100).await;
                    let _ = self.eval(crate::js::TWO_FRAMES_JS).await;
                } else {
                    ms(900).await;
                }
                self.snap().await?;
            }
        }
        if n > 0 {
            self.say(format!("[burst] {n} lines in {}s, {again} repeats (engine state)", t0.elapsed().as_secs()));
        }
        Ok(n)
    }

    pub async fn renpy_unstick(&mut self) -> R<Option<bool>> {
        let Some(st) = self.rstate().await else { return Ok(None) };
        let buttons: Vec<String> = st
            .focus
            .iter()
            .take(8)
            .map(|f| format!("{}:{}{}", f.screen, f.actions.join("/"), if f.text.is_empty() { String::new() } else { format!(" \"{}\"", f.text.chars().take(15).collect::<String>()) }))
            .collect();
        self.say(format!("[renpy] stuck on: {}screens [{}] buttons [{}]", if st.main_menu { "main menu, " } else { "" }, st.screens.join(","), buttons.join(", ")));
        let before = self.tiny().await;
        if self.renpy_step(&st, true).await? != "story" {
            return Ok(Some(self.changed(&before, 2.0).await));
        }
        self.press(&tab::ENTER).await?;
        Ok(Some(self.changed(&before, 2.0).await))
    }

    /// With the bridge: Ren'Py's own idea of the screen; back at the main menu with a
    /// Start button for the third time ends the run.
    pub async fn renpy_answer(&mut self) -> R<Option<bool>> {
        let Some(st) = self.rstate().await else { return Ok(None) };
        if st.main_menu && st.focus.iter().any(|f| f.actions.iter().any(|a| a == "Start")) {
            self.restarts += 1;
            if self.restarts > 2 {
                return stop("back at the main menu");
            }
        }
        let did = self.renpy_step(&st, true).await?;
        if did == "story" {
            return Ok(Some(false));
        }
        ms(600).await;
        Ok(Some(true))
    }

    pub async fn renpy_dialogue_up(&mut self) -> bool {
        match self.rstate().await {
            Some(st) => (st.screens.iter().any(|s| s == "say" || s == "nvl")) && !st.screens.iter().any(|s| s == "choice"),
            None => false,
        }
    }
}

/// A menu button into the gallery, replays or extras, not the story.
pub(crate) fn not_story(text: &str) -> bool {
    let t = text.to_lowercase();
    ["gallery", "replay", "extra", "bonus", "scene select", "memories", "cheat"].iter().any(|w| t.contains(w))
}

#[cfg(test)]
mod start_tests {
    #[test]
    fn gallery_is_not_a_start() {
        assert!(super::not_story("Gallery"));
        assert!(super::not_story("Scene Replay"));
        assert!(!super::not_story("Start Ep.30"));
        assert!(!super::not_story("New Game"));
    }
}

/// What a new shot needs to differ in, from RENPY_SIG's "|"-joined image names: the
/// bottom image (the background or CG, its whole name: `bg room` vs `bg street`) and the
/// tags of the rest (`eileen happy` to `eileen sad` is the same picture for the gallery).
pub(crate) fn scene_key(names: &str) -> Vec<String> {
    let mut key = Vec::new();
    for (i, n) in names.split('|').map(str::trim).filter(|n| !n.is_empty()).enumerate() {
        key.push(if i == 0 { n.to_string() } else { n.split_whitespace().next().unwrap_or(n).to_string() });
    }
    key
}

/// Only a black / white screen (a fade between scenes).
pub(crate) fn blank_scene(key: &[String]) -> bool {
    key.len() == 1 && matches!(key[0].as_str(), "black" | "white" | "bg black" | "bg white")
}

#[cfg(test)]
mod scene_tests {
    use super::{blank_scene, scene_key};
    #[test]
    fn expressions_do_not_make_a_new_scene() {
        assert_eq!(scene_key("bg room|eileen happy"), scene_key("bg room|eileen sad"));
        assert_ne!(scene_key("bg room|eileen happy"), scene_key("bg street|eileen happy"));
        assert_ne!(scene_key("bg room|eileen happy"), scene_key("bg room|eileen happy|lucy"));
        assert_ne!(scene_key("a11_003"), scene_key("a11_004"));
        assert!(blank_scene(&scene_key("black")));
        assert!(!blank_scene(&scene_key("black|eileen")));
    }
}
