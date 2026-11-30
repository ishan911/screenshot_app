//! RPG Maker MV/MZ through the engine (session.js "RPG Maker", screens.py
//! L1628-1750): its state, its keys, its events and maps.

use super::{is_truthy, ms, now, Session, R};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::time::Duration;

fn b(v: &Value, k: &str) -> bool {
    is_truthy(&Some(v[k].clone()))
}

fn sig_text(sig: &str) -> String {
    let parts: Vec<&str> = sig.split('~').collect();
    if parts.len() >= 9 { parts[5..parts.len() - 3].join("~") } else { String::new() }
}

impl Session {
    pub async fn rm_state(&self) -> Option<Value> {
        self.ev("RPGM_STATE_JS", None).await.filter(|v| v.is_object())
    }

    async fn rm_key(&self, code: i64, times: i64) {
        self.ev("RPGM_KEY_JS", Some(json!([code, times]))).await;
    }

    async fn rm_sig(&self) -> Option<String> {
        self.ev("RPGM_SIG_JS", None).await.and_then(|v| v.as_str().map(str::to_string))
    }

    pub async fn rm_start(&mut self) -> R<()> {
        let mut st = self.rm_state().await;
        if st.as_ref().map(|s| b(s, "onMap") && b(s, "map")).unwrap_or(false) {
            return Ok(());
        }
        self.say("[rpgm] new game");
        self.ev("RPGM_NEW_GAME_JS", None).await;
        let end = now() + Duration::from_secs(30);
        while now() < end {
            self.check_stop()?;
            ms(500).await;
            st = self.rm_state().await;
            if st.as_ref().map(|s| b(s, "onMap") && b(s, "map") && !b(s, "transferring")).unwrap_or(false) {
                break;
            }
        }
        let here = st.as_ref().and_then(|s| s["map"].as_i64());
        let infos = self.eval("$dataMapInfos.filter(m => m).map(m => m.id)").await;
        self.rm_maps = infos
            .and_then(|v| v.as_array().map(|a| a.iter().filter_map(Value::as_i64).collect::<Vec<_>>()))
            .unwrap_or_default()
            .into_iter()
            .filter(|m| Some(*m) != here)
            .collect();
        Ok(())
    }

    pub async fn rm_worth_shot(&self, attempt: u32) -> bool {
        // a picture (CG) is up: worth a shot; a message alone is not (the box is hidden
        // at the grab, but a frame per message flooded the pool with one scene)
        let up = self.eval("!!($gameScreen && $gameScreen._pictures.some(p => p && p._name))").await;
        is_truthy(&up) || attempt % 12 == 0
    }

    pub async fn rm_step(&mut self) -> R<bool> {
        if self.truthy("RPGM_RESUME_JS", None).await {
            self.say("[rpgm] game was paused (focus plugin): resumed");
        }
        let sig = self.rm_sig().await;
        let did = self.rm_step_inner().await?;
        let cur = self.rm_sig().await;
        if let Some(c) = &cur {
            let text = sig_text(c);
            if !text.is_empty() && self.rm_texts.insert(text) {
                self.moved = now();
            }
        }
        if did || (sig.is_some() && cur != sig) {
            self.rm_same = 0;
            return Ok(true);
        }
        self.rm_same += 1;
        if self.rm_same >= 3 && self.truthy("RPGM_UNWAIT_JS", None).await {
            self.say("[rpgm] cutscene stuck waiting on a move route: skipped the wait");
            self.rm_same = 0;
            return Ok(true);
        }
        Ok(false)
    }

    async fn rm_step_inner(&mut self) -> R<bool> {
        let Some(st) = self.rm_state().await else { return Ok(false) };
        let before = self.tiny().await;
        let scene = st["scene"].as_str().unwrap_or("");
        if scene == "Scene_Name" {
            self.eval("SceneManager._scene.onInputOk()").await;
            return Ok(self.changed(&before, 2.0).await);
        }
        if !b(&st, "onMap") && !b(&st, "busy") {
            if scene == "Scene_Title" || scene == "Scene_Gameover" {
                self.ev("RPGM_NEW_GAME_JS", None).await;
            } else {
                self.rm_key(27, 1).await;
            }
            return Ok(self.changed(&before, 2.0).await);
        }
        if b(&st, "choice") {
            let w = self.ev("RPGM_CHOICE_JS", None).await.unwrap_or(json!({ "opts": [], "active": true }));
            if !b(&w, "active") && self.rm_choice_waits < 10 {
                self.rm_choice_waits += 1;
                ms(300).await;
                return Ok(true);
            }
            self.rm_choice_waits = 0;
            let mut opts: Vec<String> = w["opts"].as_array().map(|a| a.iter().map(|o| o.as_str().map(str::to_string).unwrap_or_else(|| o.to_string())).collect()).unwrap_or_default();
            if opts.is_empty() {
                let n = st["choices"].as_i64().unwrap_or(1).max(1);
                opts = (0..n).map(|i| i.to_string()).collect();
            }
            let mut k = vec![json!("rpgm"), st["map"].clone()];
            k.extend(opts.iter().map(|o| json!(o)));
            self.checkpoint(serde_json::to_string(&k).unwrap(), opts.len()).await;
            // rotate per question; never "Skip" until the others were tried
            let qkey = serde_json::to_string(&opts).unwrap();
            let seen = {
                let s = self.rm_choices.entry(qkey).or_insert(0);
                *s += 1;
                *s - 1
            };
            let skip = regex::Regex::new(r"(?i)\b(skip|no|leave|quit|exit)\b").unwrap();
            let ok: Vec<usize> = (0..opts.len()).filter(|&i| !skip.is_match(&opts[i])).collect();
            let mut order = ok.clone();
            order.extend((0..opts.len()).filter(|i| !ok.contains(i)));
            let pick = if order.is_empty() { 0 } else { order[seen % order.len()] };
            self.ev("RPGM_CHOOSE_JS", Some(json!(pick))).await;
            ms(150).await;
            self.rm_key(13, 1).await;
            return Ok(self.changed(&before, 2.0).await);
        }
        if b(&st, "busy") || b(&st, "running") || b(&st, "input") {
            self.rm_key(13, 1).await;
            return Ok(self.changed(&before, 1.5).await);
        }
        // free on the map: run an event here, now and then go elsewhere
        self.rm_free += 1;
        let map = st["map"].as_i64().unwrap_or(0);
        let tried = self.rm_tried.entry(map).or_default().clone();
        let counts: Vec<u32> = tried.values().copied().collect();
        if (self.rm_free % 10 == 0 || (counts.iter().all(|&v| v >= 2) && counts.len() > 3)) && !self.rm_maps.is_empty() {
            let next = self.rm_maps.remove(0);
            self.say(format!("[rpgm] map {next}"));
            self.ev("RPGM_TRANSFER_JS", Some(json!(next))).await;
            ms(1200).await;
            return Ok(self.changed(&before, 2.0).await);
        }
        let ev = self.ev("RPGM_EVENT_JS", Some(json!(tried))).await;
        match ev.filter(|v| is_truthy(&Some(v.clone()))) {
            Some(e) => {
                let key = e.as_str().map(str::to_string).unwrap_or_else(|| e.to_string());
                *self.rm_tried.entry(map).or_default().entry(key).or_insert(0) += 1;
            }
            None => self.rm_key(13, 1).await,
        }
        Ok(self.changed(&before, 2.0).await)
    }

    pub async fn rm_dialogue_up(&self) -> bool {
        match self.rm_state().await {
            Some(st) => {
                let scene = st["scene"].as_str().unwrap_or("");
                b(&st, "busy") && !b(&st, "choice") && (scene == "Scene_Map" || scene == "Scene_Battle")
            }
            None => false,
        }
    }

    /// RPG Maker dialogue: the engine says when the line and the scene changed.
    pub async fn burst_engine(&mut self, cap: u32) -> R<u32> {
        let (mut n, mut still, mut again, mut last_snap) = (0u32, 0, 0, 0u32);
        let t0 = now();
        let mut texts = HashSet::new();
        let mut scene = self.ev("RPGM_SCENE_JS", None).await;
        while n < cap {
            self.check_time()?;
            if !self.rm_dialogue_up().await {
                break;
            }
            let before = self.rm_sig().await;
            self.rm_key(13, 1).await;
            let mut cur = before.clone();
            let end = now() + Duration::from_secs(2);
            while now() < end {
                ms(40).await;
                cur = self.rm_sig().await;
                if cur.is_some() && cur != before {
                    break;
                }
            }
            let Some(c) = cur.filter(|c| Some(c) != before.as_ref()) else {
                still += 1;
                if still >= 2 {
                    break;
                }
                continue;
            };
            still = 0;
            n += 1;
            let text = sig_text(&c);
            if !text.is_empty() && texts.contains(&text) {
                again += 1;
                if again >= 3 {
                    self.say(format!("[burst] the dialogue repeats after {n} lines: a loop, stopping"));
                    break;
                }
                continue;
            }
            if !text.is_empty() {
                texts.insert(text.clone());
                self.rm_texts.insert(text);
            }
            self.moved = now();
            self.new_at = now();
            self.lines += 1;
            self.tick();
            let sc = self.ev("RPGM_SCENE_JS", None).await;
            if sc != scene || n - last_snap >= 8 {
                scene = sc;
                last_snap = n;
                let until = now() + Duration::from_secs(3);
                ms(150).await;
                while now() < until && !self.truthy("RPGM_STILL_JS", None).await {
                    ms(100).await;
                }
                self.snap().await?;
            }
        }
        if n > 0 {
            self.say(format!("[burst] {n} lines in {}s, {again} repeats", t0.elapsed().as_secs()));
        }
        Ok(n)
    }
}
