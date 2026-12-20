//! What works on any engine: Space, green highlighted choices, unsticking, the hover
//! sweep for canvas buttons, and dialogue by pixels (session.js L541, L745-1037).

use super::{grey_of, is_truthy, ms, now, stop, Session, R};

/// The page's visible text box, or null (a JS function expression).
pub const FIND_INPUT_JS: &str = "() => [...document.querySelectorAll('input:not([type=hidden]):not([type=checkbox]):not([type=radio]):not([type=button]):not([type=submit]):not([type=range]), textarea')].find(e => { const r = e.getBoundingClientRect(); return r.width > 20 && r.height > 8 && e.offsetParent !== null && getComputedStyle(e).visibility !== 'hidden' && !e.disabled && !e.readOnly; }) || null";
use crate::shots;
use crate::tab;
use std::time::Duration;

impl Session {
    pub async fn space(&mut self, cap: f64, quiet: bool) -> R<bool> {
        if self.keys_idle() {
            return Ok(false);
        }
        let before = self.tiny().await;
        if let (Some(b), Some(dead)) = (&before, &self.space_dead) {
            if shots::mean_diff(&grey_of(b), dead) < 3.0 {
                return Ok(false);
            }
        }
        self.press(&tab::SPACE).await?;
        if self.wait_change(&before, cap, 1.2, 350).await {
            if !self.moved_somewhere().await {
                if self.keys_idle() {
                    self.say(format!("[space] changes the screen but nothing new comes ({}x)", self.idle_moves));
                }
                return Ok(!self.keys_idle());
            }
            self.space_dead = None;
            if !quiet {
                self.say("[space] moved on");
            }
            return Ok(true);
        }
        if let Some(b) = &before {
            self.space_dead = Some(grey_of(b));
        }
        self.say("[space] nothing");
        Ok(false)
    }

    /// (x, y) of a bright green highlighted option mid screen, on a 640-wide frame.
    async fn find_choice_menu(&self) -> Option<(f64, f64)> {
        let g = self.tab.grab(Some(640.0), 80, None).await.ok()?;
        let w = 640u32;
        let h = (640.0 * self.vh / self.vw).round() as u32;
        let px = shots::thumb(&g.image, w, h);
        let (y0, y1, x0, x1) = ((h as f64 * 0.1) as u32, (h as f64 * 0.85) as u32, (w as f64 * 0.15) as u32, (w as f64 * 0.85) as u32);
        let (mut n, mut sx, mut sy) = (0f64, 0f64, 0f64);
        for y in y0..y1 {
            for x in x0..x1 {
                let i = ((y * w + x) * 3) as usize;
                if px[i + 1] > 200.0 && px[i] < 90.0 && px[i + 2] < 90.0 {
                    n += 1.0;
                    sx += x as f64;
                    sy += y as f64;
                }
            }
        }
        // 25 pixels at full size, in this smaller frame
        if n < (25.0 * (w as f64 / self.vw).powi(2)).max(3.0) {
            return None;
        }
        Some((sx / n * self.vw / w as f64, sy / n * self.vh / h as f64))
    }

    pub async fn answer_choice(&mut self) -> R<bool> {
        if self.bridge {
            if let Some(did) = self.renpy_answer().await? {
                return Ok(did);
            }
        }
        let Some((x, y)) = self.find_choice_menu().await else { return self.ocr_choice().await };
        let key = format!("{},{}", (x / 100.0).round(), (y / 100.0).round());
        if *self.dead_spots.get(&key).unwrap_or(&0) >= 2 {
            return Ok(false);
        }
        let before = self.tiny().await;
        self.tap(x, y).await?;
        if self.changed(&before, 1.0).await {
            return Ok(true);
        }
        *self.dead_spots.entry(key).or_insert(0) += 1;
        Ok(false)
    }

    /// Ren'Py with the bridge off or silent (answer_choice gets here only then): a choice menu read by OCR ("Skip Intro?" Yes / No,
    /// small text on black that Space, Enter and the hover sweep never answer). A
    /// GOOD_WORDS choice first, BAD_WORDS last, else the one tried least.
    async fn ocr_choice(&mut self) -> R<bool> {
        if self.engine != "renpy" || !crate::ocr::available() {
            return Ok(false);
        }
        let here = self.tiny().await.map(|t| grey_of(&t));
        if let (Some(h), Some(dead)) = (&here, &self.ocr_dead) {
            if shots::mean_diff(h, dead) < 3.0 {
                return Ok(false);
            }
        }
        let Ok(g) = self.tab.grab(None, 85, None).await else { return Ok(false) };
        let choices = tokio::task::spawn_blocking(move || crate::ocr::find_choices(&g.image)).await.unwrap_or_default();
        if choices.is_empty() {
            self.ocr_dead = here;
            return Ok(false);
        }
        let good = crate::js::words("GOOD_WORDS");
        let bad = crate::js::words("BAD_WORDS");
        let has = |l: &crate::ocr::Line, list: &[&str]| {
            l.text.to_lowercase().split(|c: char| !c.is_alphanumeric()).any(|w| list.contains(&w))
        };
        let rank = |l: &crate::ocr::Line| if has(l, &good) { 0 } else if has(l, &bad) { 2 } else { 1 };
        let mut order: Vec<&crate::ocr::Line> = choices.iter().collect();
        order.sort_by_key(|l| (self.ocr_picked.get(&l.text).copied().unwrap_or(0), rank(l)));
        let pick = order[0].clone();
        *self.ocr_picked.entry(pick.text.clone()).or_insert(0) += 1;
        let (x, y) = (pick.x as f64 * self.vw, pick.y as f64 * self.vh);
        let texts: Vec<&str> = choices.iter().map(|l| l.text.as_str()).collect();
        self.say(format!("[choice] read on screen {texts:?}: {} @{x:.0},{y:.0}", pick.text));
        let before = self.tiny().await;
        self.tap(x, y).await?;
        if self.changed(&before, 1.5).await {
            return Ok(true);
        }
        self.ocr_dead = here;
        Ok(false)
    }

    /// A text box waiting for the player (Ren'Py's web input: "What is your name?"):
    /// its prompt, or None.
    pub async fn input_up(&self) -> Option<String> {
        let v = self.eval(&format!("(() => {{ const el = ({FIND_INPUT_JS})(); if (!el) return null; let p = el.parentElement, t = ''; for (let i = 0; i < 3 && p && !t; i++, p = p.parentElement) t = (p.innerText || '').trim(); return t.slice(0, 200) || ' '; }})()")).await?;
        v.as_str().map(str::to_string)
    }

    /// What a player types into a name box: the default the game offers, else a name
    /// for who it asks about. None: the box asks a character's age, which is not
    /// answered (Pongo Delta asked it over a child-like character).
    pub fn answer_for(prompt: &str) -> Option<String> {
        let p = prompt.to_lowercase();
        if regex::Regex::new(r"\bhow old\b|\bage\b|\bages\b").unwrap().is_match(&p) {
            return None;
        }
        if let Some(c) = regex::Regex::new(r"(?i)default\W{0,3}\s*([A-Za-z][A-Za-z' -]{0,20}[A-Za-z])").unwrap().captures(prompt) {
            return Some(c[1].to_string());
        }
        let female = regex::Regex::new(r"\b(female|her|she|girl|woman|wife|sister|mother|mom|mum|daughter|aunt|lady)\b").unwrap().is_match(&p);
        Some(if female { "Emma" } else { "Jack" }.into())
    }

    /// Fills a text box the game waits on and presses Enter, like a player. An age
    /// question ends the run for a person to review the game.
    pub async fn answer_input(&mut self) -> R<bool> {
        let Some(prompt) = self.input_up().await else { return Ok(false) };
        let Some(text) = Self::answer_for(&prompt) else {
            return stop(format!("the game asks a character's age (\"{}\"): left for a person to review", prompt.trim()));
        };
        let set = format!(
            "((v) => {{ const el = ({FIND_INPUT_JS})(); if (!el) return false; el.focus(); const d = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(el), 'value'); d.set.call(el, v); el.dispatchEvent(new Event('input', {{ bubbles: true }})); return true; }})({})",
            serde_json::to_string(&text).unwrap()
        );
        if !is_truthy(&self.eval(&set).await) {
            return Ok(false);
        }
        let before = self.tiny().await;
        self.tab.press(&tab::ENTER).await;
        let moved = self.changed(&before, 2.0).await;
        self.say(format!("[input] \"{}\": typed {text}{}", prompt.trim(), if moved { "" } else { " (nothing moved yet)" }));
        Ok(moved || self.input_up().await.is_none())
    }

    pub async fn unstick(&mut self) -> R<bool> {
        if self.bridge {
            if let Some(did) = self.renpy_unstick().await? {
                return Ok(did);
            }
        }
        if self.engine == "rpgm" {
            return self.rm_step().await;
        }
        if self.engine == "html" && !self.dom_blind && self.dom_step().await? {
            return Ok(true);
        }
        if self.space(1.5, false).await? {
            return Ok(true);
        }
        for fy in [0.35, 0.45, 0.25, 0.55, 0.65, 0.15] {
            let before = self.tiny().await;
            self.tap(self.vw * 0.5, self.vh * fy).await?;
            if self.changed(&before, 1.0).await {
                return Ok(true);
            }
        }
        self.hover_click().await
    }

    /// Canvas games: buttons light up under the mouse. Sweep a grid, click what lit.
    async fn hover_click(&mut self) -> R<bool> {
        // a sweep that found nothing on this screen is not done again here (each
        // costs ~30 s; on a static page it was most of the run)
        let here = self.tiny().await.map(|t| grey_of(&t));
        if self.hover_targets.is_empty() {
            if let Some(h) = &here {
                if self.hover_empty.iter().any(|e| shots::mean_diff(e, h) < 4.0) {
                    return Ok(false);
                }
            }
            let (cols, rows) = (16usize, 9usize);
            let (cw, ch) = (self.vw / cols as f64, self.vh / rows as f64);
            self.tab.mouse_move(1.0, 1.0).await;
            ms(150).await;
            let Some(base) = self.tab.medium().await else { return Ok(false) };
            let mut hits = Vec::new();
            for r in 0..rows - 1 {
                for c in 0..cols {
                    self.check_time()?;
                    self.tab.mouse_move(cw * (c as f64 + 0.5), ch * (r as f64 + 0.5)).await;
                    ms(60).await;
                    let Some(cur) = self.tab.medium().await else { continue };
                    let (mut s, mut n) = (0f32, 0f32);
                    for y in (r * 12).saturating_sub(12)..(r * 12 + 24).min(108) {
                        for x in (c * 12).saturating_sub(12)..(c * 12 + 24).min(192) {
                            s += (cur[y * 192 + x] - base[y * 192 + x]).abs();
                            n += 1.0;
                        }
                    }
                    if s / n > 6.0 {
                        hits.push((c as f64 * cw + cw / 2.0, r as f64 * ch + ch / 2.0));
                    }
                }
            }
            let half = self.vw / 2.0;
            hits.sort_by(|a, b| {
                (a.0 > half).cmp(&(b.0 > half)).then(a.1.partial_cmp(&b.1).unwrap()).then(a.0.partial_cmp(&b.0).unwrap())
            });
            for (x, y) in hits {
                if self.hover_targets.iter().all(|(tx, ty)| (x - tx).abs() > cw * 1.5 || (y - ty).abs() > ch * 1.5) {
                    self.hover_targets.push((x, y));
                }
            }
            self.say(format!("[hover] {} buttons found", self.hover_targets.len()));
            if self.hover_targets.is_empty() {
                if let Some(h) = here {
                    self.hover_empty.push(h);
                }
                return Ok(false);
            }
        }
        let (x, y) = self.hover_targets.remove(0);
        let before = self.tiny().await;
        self.tap(x, y).await?;
        let changed = self.changed(&before, 2.0).await;
        if changed {
            self.hover_targets.clear();
        }
        Ok(changed)
    }

    pub async fn dialogue_up(&mut self) -> bool {
        if self.engine == "rpgm" {
            return self.rm_dialogue_up().await;
        }
        if self.engine == "renpy" && self.bridge {
            return self.renpy_dialogue_up().await;
        }
        false
    }

    /// Dialogue on other engines: press on while each press moves the text.
    pub async fn burst(&mut self, cap: u32) -> R<u32> {
        let (mut n, mut still, mut again, mut last_snap) = (0u32, 0, 0, 0u32);
        let t0 = now();
        let mut last_note = t0;
        let mut now_s: Option<Vec<f32>> = None;
        let mut reference = self.tiny().await;
        let mut seen: Vec<Vec<f32>> = Vec::new();
        let settle = if self.fast_on { 0 } else { 120 };
        while n < cap {
            self.check_time()?;
            // with the bridge, ask Ren'Py whether dialogue is still up (an animated
            // menu changes every frame on a real GPU)
            if self.bridge && !self.say_up().await {
                break;
            }
            let before = match now_s.take() {
                Some(s) => Some(s),
                None => self.sharp().await,
            };
            self.press(&tab::ENTER).await?;
            if !self.sharp_change(&before, 0.9, settle).await {
                still += 1;
                if still >= 2 {
                    break;
                }
                continue;
            }
            still = 0;
            n += 1;
            now_s = self.sharp().await;
            if let Some(s) = &now_s {
                if seen.iter().any(|f| !tab::sharp_differs(Some(f), Some(s), 0.0002)) {
                    again += 1;
                    if again >= 3 {
                        self.say(format!("[burst] the dialogue repeats after {n} lines: a loop, stopping"));
                        break;
                    }
                    continue;
                }
                if seen.len() > 40 {
                    seen.remove(0);
                }
                seen.push(s.clone());
            }
            self.moved = now();
            self.lines += 1;
            self.tick();
            if now().duration_since(last_note) > Duration::from_secs(30) {
                last_note = now();
                self.say(format!("[burst] {n} lines, {}s", t0.elapsed().as_secs()));
            }
            let cur = self.tiny().await;
            let (Some(r), Some(c)) = (&reference, &cur) else {
                reference = cur;
                continue;
            };
            // share of 32x18 cells redrawn; and in the top 2/3 (the picture, not the text)
            let top_rows = 12usize;
            let (mut cells, mut top) = (0usize, 0usize);
            for cell in 0..32 * 18 {
                let i = cell * 3;
                let d = ((c[i] - r[i]).abs() + (c[i + 1] - r[i + 1]).abs() + (c[i + 2] - r[i + 2]).abs()) / 3.0;
                if d > 12.0 {
                    cells += 1;
                    if cell / 32 < top_rows {
                        top += 1;
                    }
                }
            }
            let art = cells as f32 / (32.0 * 18.0);
            let pic = top as f32 / (32.0 * top_rows as f32);
            if art > 0.3 || (n - last_snap >= 8 && pic > 0.05) {
                last_snap = n;
                if !self.fast_on {
                    self.steady(1.5).await;
                }
                self.snap().await?;
                reference = self.tiny().await;
                now_s = None;
            }
        }
        if n > 0 {
            self.say(format!("[burst] {n} lines in {}s, {again} repeats", t0.elapsed().as_secs()));
        }
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::Session;

    #[test]
    fn a_name_box_gets_the_default_or_a_name_for_who_it_asks() {
        assert_eq!(Session::answer_for("What is your name? (Default: Jack)").as_deref(), Some("Jack"));
        assert_eq!(Session::answer_for("What is your female name?").as_deref(), Some("Emma"));
        assert_eq!(Session::answer_for("Enter your name").as_deref(), Some("Jack"));
        assert_eq!(Session::answer_for("What's her name? Default: Lisa").as_deref(), Some("Lisa"));
    }

    #[test]
    fn an_age_question_is_not_answered() {
        assert_eq!(Session::answer_for("How old is she? (Default: 18). Don't leave blank."), None);
        assert_eq!(Session::answer_for("Enter her age"), None);
    }
}
