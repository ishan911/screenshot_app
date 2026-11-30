//! HTML games (Twine/SugarCube and hand-made pages): links and buttons from the DOM
//! (session.js domStep, screens.py L1754).

use super::{is_truthy, Session, R};
use crate::js;
use crate::tab;
use serde_json::Value;
use std::collections::HashSet;

fn link_words(text: &str) -> HashSet<String> {
    regex::Regex::new(r"[a-z][a-z0-9]*|18")
        .unwrap()
        .find_iter(&text.to_lowercase())
        .map(|m| m.as_str().to_string())
        .collect()
}

#[derive(Clone)]
struct Link {
    i: i64,
    text: String,
    x: f64,
    y: f64,
    zone: String,
}

impl Session {
    pub async fn dom_step(&mut self) -> R<bool> {
        if self.engine != "html" {
            return Ok(false);
        }
        let name = js::script("NAME_FOR_PROMPTS");
        let inputs = self.ev("DOM_INPUTS_JS", None).await.and_then(|v| v.as_array().cloned()).unwrap_or_default();
        for i in inputs {
            self.eval(&format!(
                "(() => {{ const e = document.querySelector('[data-shot-in=\"{i}\"]'); if (!e) return; e.focus(); e.value = {}; e.dispatchEvent(new Event('input', {{bubbles: true}})); e.dispatchEvent(new Event('change', {{bubbles: true}})); }})()",
                serde_json::to_string(name).unwrap()
            ))
            .await;
            self.say(format!("[dom] typed {name} into a text box"));
        }
        if self.dom_blind {
            return Ok(false);
        }
        let Some(got) = self.ev("DOM_LINKS_JS", None).await else { return Ok(false) };
        let links: Vec<Link> = got["links"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|l| Link {
                        i: l["i"].as_i64().unwrap_or(0),
                        text: l["text"].as_str().unwrap_or("").to_string(),
                        x: l["x"].as_f64().unwrap_or(0.0),
                        y: l["y"].as_f64().unwrap_or(0.0),
                        zone: l["zone"].as_str().unwrap_or("main").to_string(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        if !links.is_empty() {
            self.dom_empty = 0;
        } else {
            self.dom_empty += 1;
            if self.dom_empty >= 3 && self.truthy("BIG_CANVAS_JS", None).await {
                self.dom_blind = true;
                self.say("[dom] no links and a big canvas: a canvas game, clicking instead");
                return Ok(false);
            }
        }
        let skip = js::words("DOM_SKIP_WORDS");
        let usable: Vec<Link> = links.iter().filter(|l| !link_words(&l.text).iter().any(|w| skip.contains(&w.as_str()))).cloned().collect();
        let main_links: Vec<Link> = usable.iter().filter(|l| l.zone == "main").cloned().collect();
        let mut main = if main_links.is_empty() { usable } else { main_links };
        let key = |l: &Link| if l.text.is_empty() { format!("@{},{}", (l.x / 10.0).round() * 10.0, (l.y / 10.0).round() * 10.0) } else { l.text.clone() };
        let mut goodish: HashSet<String> = js::words("GOOD_WORDS").iter().map(|s| s.to_string()).collect();
        goodish.insert("next".into());
        let clicks = self.dom_clicks.clone();
        let worn = |l: &Link| clicks.get(&key(l)).copied().unwrap_or(0) + if link_words(&l.text).is_empty() { 5 } else { 0 };
        main.sort_by(|a, b| {
            worn(a).cmp(&worn(b)).then_with(|| {
                let ga = link_words(&a.text).iter().any(|w| goodish.contains(w));
                let gb = link_words(&b.text).iter().any(|w| goodish.contains(w));
                gb.cmp(&ga)
            })
        });
        let pick = main.first().filter(|l| worn(l) < 12).cloned();
        let Some(pick) = pick else {
            self.dom_misses += 1;
            if self.dom_misses >= 2 && !links.is_empty() {
                self.dom_misses = 0;
                if is_truthy(&self.eval("!!(window.SugarCube && SugarCube.Engine && SugarCube.Engine.backward())").await) {
                    self.say("[dom] dead end: going back");
                }
                if self.truthy("DIALOG_OPEN_JS", None).await {
                    self.say("[dom] dead end: closing a dialog");
                    self.press(&tab::ESCAPE).await?;
                }
            }
            return Ok(false);
        };
        self.dom_misses = 0;
        let k = key(&pick);
        *self.dom_clicks.entry(k.clone()).or_insert(0) += 1;
        self.say(format!("[dom] {}", if pick.text.is_empty() { k.clone() } else { pick.text.chars().take(60).collect() }));
        let before = self.tiny().await;
        let bx = self
            .eval(&format!(
                "(() => {{ const e = document.querySelector('[data-shot-i=\"{}\"]'); if (!e) return null; e.scrollIntoView({{block: 'center', inline: 'center'}}); const r = e.getBoundingClientRect(); return [r.x + r.width / 2, r.y + r.height / 2]; }})()",
                pick.i
            ))
            .await;
        let Some(xy) = bx.and_then(|v| v.as_array().map(|a| a.iter().filter_map(Value::as_f64).collect::<Vec<_>>())).filter(|a| a.len() == 2) else {
            *self.dom_clicks.entry(k).or_insert(0) += 3;
            return Ok(false);
        };
        self.tap(xy[0], xy[1]).await?;
        let changed = self.changed(&before, 2.0).await;
        if !changed {
            *self.dom_clicks.entry(k).or_insert(0) += 3;
            self.say("[dom] ... nothing changed");
        } else if let Some(page) = self.eval("document.body.innerText.slice(0, 2000)").await.and_then(|v| v.as_str().map(str::to_string)) {
            let story = js::words("STORY_WORDS");
            if !self.dom_pages.contains(&page) && link_words(&pick.text).iter().any(|w| story.contains(&w.as_str())) {
                self.dom_pages.insert(page);
                *self.dom_clicks.entry(k).or_insert(0) -= 1;
            }
        }
        self.ev("SCROLL_TOP_JS", None).await;
        Ok(changed)
    }
}
