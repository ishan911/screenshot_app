//! One game window as the player drives it: scripts in the page, input made the
//! way a player makes it (held clicks and keys), and screenshots at any width.
//! The extension's player/session.js "page access", "input" and "frames" parts.

use crate::chrome::{raw, VIEW_H, VIEW_W};
use crate::js;
use crate::shots;
use anyhow::{anyhow, Result};
use base64::Engine as _;
use chromiumoxide::Page;
use image::DynamicImage;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::time::sleep;

/// A captured frame: the decoded image and the JPEG it came as (for upload).
pub struct Grab {
    pub image: DynamicImage,
    pub jpeg: Vec<u8>,
}

#[derive(Clone)]
pub struct GameTab {
    pub page: Page,
    pub vw: f64,
    pub vh: f64,
    /// Total ms spent waiting on screenshots and their count, for [diagnose] lines.
    grab_ms: Arc<AtomicU64>,
    grabs: Arc<AtomicU64>,
}

pub struct Key {
    pub key: &'static str,
    pub code: &'static str,
    pub vk: i64,
    pub text: Option<&'static str>,
}

pub const SPACE: Key = Key { key: " ", code: "Space", vk: 32, text: Some(" ") };
pub const ENTER: Key = Key { key: "Enter", code: "Enter", vk: 13, text: Some("\r") };
pub const ESCAPE: Key = Key { key: "Escape", code: "Escape", vk: 27, text: None };
pub const KEY_H: Key = Key { key: "h", code: "KeyH", vk: 72, text: Some("h") };
pub const ARROWS: [Key; 4] = [
    Key { key: "ArrowUp", code: "ArrowUp", vk: 38, text: None },
    Key { key: "ArrowDown", code: "ArrowDown", vk: 40, text: None },
    Key { key: "ArrowLeft", code: "ArrowLeft", vk: 37, text: None },
    Key { key: "ArrowRight", code: "ArrowRight", vk: 39, text: None },
];

impl GameTab {
    pub fn new(page: Page) -> Self {
        GameTab {
            page,
            vw: VIEW_W as f64,
            vh: VIEW_H as f64,
            grab_ms: Arc::new(AtomicU64::new(0)),
            grabs: Arc::new(AtomicU64::new(0)),
        }
    }

    pub async fn cdp(&self, method: &'static str, params: Value) -> Result<Value> {
        raw(&self.page, method, params).await
    }

    /// A JS expression's value, or None on any error (screens.py rm_eval).
    pub async fn eval(&self, expression: &str, await_promise: bool) -> Option<Value> {
        let r = self
            .cdp("Runtime.evaluate", json!({
                "expression": expression, "returnByValue": true, "awaitPromise": await_promise, "userGesture": true,
            }))
            .await
            .ok()?;
        if r.get("exceptionDetails").is_some() {
            return None;
        }
        r["result"].get("value").cloned().filter(|v| !v.is_null())
    }

    /// One of screens.py's `(arg) => ...` scripts called with `arg`.
    pub async fn ev(&self, script: &str, arg: Option<Value>) -> Option<Value> {
        let a = arg.map(|v| v.to_string()).unwrap_or_default();
        self.eval(&format!("({script})({a})"), true).await
    }

    pub async fn ev_named(&self, name: &str, arg: Option<Value>) -> Option<Value> {
        self.ev(js::script(name), arg).await
    }

    pub async fn mouse_move(&self, x: f64, y: f64) {
        let _ = self.cdp("Input.dispatchMouseEvent", json!({ "type": "mouseMoved", "x": x, "y": y })).await;
    }

    /// A click as a player makes it: held ~80 ms (engines that read the mouse once a frame).
    pub async fn tap(&self, x: f64, y: f64) {
        let base = json!({ "x": x, "y": y, "button": "left", "clickCount": 1 });
        let with = |t: &str, buttons: i64| {
            let mut v = base.clone();
            v["type"] = json!(t);
            v["buttons"] = json!(buttons);
            v
        };
        self.mouse_move(x, y).await;
        let _ = self.cdp("Input.dispatchMouseEvent", with("mousePressed", 1)).await;
        sleep(Duration::from_millis(80)).await;
        let _ = self.cdp("Input.dispatchMouseEvent", with("mouseReleased", 0)).await;
    }

    /// A key held `hold` ms (RPG Maker under a slow GL reads keys once a frame).
    pub async fn press_for(&self, k: &Key, hold: u64) {
        self.ev_named("FOCUS_GAME_JS", None).await;
        let mut down = json!({ "key": k.key, "code": k.code, "windowsVirtualKeyCode": k.vk, "nativeVirtualKeyCode": k.vk });
        let mut up = down.clone();
        down["type"] = json!(if k.text.is_some() { "keyDown" } else { "rawKeyDown" });
        if let Some(t) = k.text {
            down["text"] = json!(t);
        }
        up["type"] = json!("keyUp");
        let _ = self.cdp("Input.dispatchKeyEvent", down).await;
        sleep(Duration::from_millis(hold)).await;
        let _ = self.cdp("Input.dispatchKeyEvent", up).await;
    }

    pub async fn press(&self, k: &Key) {
        self.press_for(k, 30).await;
    }

    /// Letters as key presses (Ren'Py's input reads key events, not insertText).
    pub async fn type_text(&self, text: &str) {
        for ch in text.chars() {
            let s = ch.to_string();
            let upper = ch.to_ascii_uppercase();
            let code = if ch.is_ascii_alphabetic() { format!("Key{upper}") } else { String::new() };
            let base = json!({ "key": s, "code": code, "windowsVirtualKeyCode": upper as i64 });
            let mut down = base.clone();
            down["type"] = json!("keyDown");
            down["text"] = json!(s);
            down["unmodifiedText"] = json!(s);
            let mut up = base;
            up["type"] = json!("keyUp");
            let _ = self.cdp("Input.dispatchKeyEvent", down).await;
            let _ = self.cdp("Input.dispatchKeyEvent", up).await;
            sleep(Duration::from_millis(60)).await;
        }
    }

    /// The view as an image `width` CSS px wide (whole width when None), at most 8 s.
    pub async fn grab(&self, width: Option<f64>, quality: i64, clip: Option<[f64; 4]>) -> Result<Grab> {
        let [x, y, w, h] = clip.unwrap_or([0.0, 0.0, self.vw, self.vh]);
        let scale = width.map(|wd| wd / w).unwrap_or(1.0);
        let t = Instant::now();
        let shot = tokio::time::timeout(
            Duration::from_secs(8),
            self.cdp("Page.captureScreenshot", json!({
                "format": "jpeg", "quality": quality, "optimizeForSpeed": true,
                "clip": { "x": x, "y": y, "width": w, "height": h, "scale": scale },
            })),
        )
        .await
        .map_err(|_| anyhow!("screenshot timed out"))??;
        self.grab_ms.fetch_add(t.elapsed().as_millis() as u64, Ordering::Relaxed);
        self.grabs.fetch_add(1, Ordering::Relaxed);
        let jpeg = base64::engine::general_purpose::STANDARD.decode(shot["data"].as_str().unwrap_or_default())?;
        let image = image::load_from_memory_with_format(&jpeg, image::ImageFormat::Jpeg)?;
        Ok(Grab { image, jpeg })
    }

    /// 32x18 RGB: "has anything changed?"
    pub async fn tiny(&self) -> Option<Vec<f32>> {
        self.grab(Some(64.0), 30, None).await.ok().map(|g| shots::thumb(&g.image, 32, 18))
    }

    /// 160x90 grey: fine enough to see one new line of text.
    pub async fn sharp(&self) -> Option<Vec<f32>> {
        self.grab(Some(320.0), 50, None).await.ok().map(|g| shots::grey(&g.image, 160, 90))
    }

    pub async fn medium(&self) -> Option<Vec<f32>> {
        self.grab(Some(384.0), 50, None).await.ok().map(|g| shots::grey(&g.image, 192, 108))
    }

    /// Mean ms per screenshot so far.
    pub fn grab_mean_ms(&self) -> u64 {
        let n = self.grabs.load(Ordering::Relaxed);
        if n == 0 { 0 } else { self.grab_ms.load(Ordering::Relaxed) / n }
    }
}

/// More than `share` of the pixels moved by over 20 grey levels.
pub fn sharp_differs(a: Option<&[f32]>, b: Option<&[f32]>, share: f32) -> bool {
    match (a, b) {
        (Some(a), Some(b)) if a.len() == b.len() => {
            a.iter().zip(b).filter(|(x, y)| (*x - *y).abs() > 20.0).count() as f32 / a.len() as f32 >= share
        }
        _ => true,
    }
}
