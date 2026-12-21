//! The own art of games that are no Ren'Py web build (that is art.rs), for "Images only":
//! - Twine: the page holds the whole story, so it names every image (`<img src>`,
//!   `[img[..]]`, `url(..)`, strings in its scripts);
//! - RPG Maker MV / MZ: the event files (data/*.json) name every picture shown
//!   (command 231), under img/pictures/, often scrambled with the key in System.json.
//! Neither says an image's size, and many are missing from our CDN (the download never
//! met them): the ones wanted are asked from the original through the server's repair, as
//! while playing, which mends the game too. Read until enough are full-screen scenes.

use crate::api::Api;
use crate::art::{base_of, picture, scene_name, spread, Art};
use crate::player::strip::{ShotInfo, Strip};
use crate::tab::Grab;
use crate::Log;
use anyhow::Result;
use base64::Engine as _;
use futures::StreamExt;
use serde_json::Value;
use std::collections::BTreeSet;

/// Images tried per game, and the distinct scenes that are enough.
const TRY: usize = 320;
const WANT: usize = 100;
/// Downloaded together, then the missing ones asked from the original.
const CHUNK: usize = 40;
/// The server copies them one after another: small asks, each answered in time.
const REPAIR_BATCH: usize = 8;
/// A scene, not a portrait, an item or a button.
const MIN_W: u32 = 600;
const MIN_H: u32 = 337;
/// The most event files read (a big game has hundreds of maps).
const MAX_MAPS: usize = 400;

#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    Twine,
    /// `key`: the images are scrambled with it; `mz`: `.png_`, else `.rpgmvp`
    Rpgm { key: Option<Vec<u8>>, mz: bool },
}

impl Kind {
    /// The engine's name for the strip and the run's report.
    pub fn engine(&self) -> &'static str {
        match self {
            Kind::Twine => "html",
            Kind::Rpgm { .. } => "rpgm",
        }
    }
}

/// What to fetch: paths under `base`, in the order to try them.
pub struct Plan {
    pub kind: Kind,
    pub base: String,
    pub paths: Vec<String>,
}

fn unescape(s: &str) -> String {
    s.replace("&quot;", "\"").replace("&#39;", "'").replace("&#x27;", "'").replace("&lt;", "<").replace("&gt;", ">").replace("&nbsp;", " ").replace("&amp;", "&")
}

/// The images a Twine page names: paths of the game's own folder only.
pub fn twine_images(html: &str) -> Vec<String> {
    // the story's text is escaped once, the markup inside it often again
    let text = unescape(&unescape(html));
    let re = regex::Regex::new(r#"(?i)["'(\[|]([^"'()\[\]|<>\n]{1,200}\.(?:png|jpe?g|webp|gif))["')\]|]"#).unwrap();
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    let mut at = 0;
    // from the end quote on: two strings may share a delimiter
    while let Some(m) = re.captures_at(&text, at) {
        let g = m.get(1).unwrap();
        at = g.end();
        let p = g.as_str().trim().replace('\\', "/");
        let p = p.trim_start_matches("./");
        // elsewhere on the web, or put together by a script: no file of the game
        if p.contains("//") || p.contains(':') || p.starts_with('/') || p.starts_with('.') || p.contains("../") || p.contains(['$', '+', '{', '`', ',', '*']) {
            continue;
        }
        let p = urlencoding::decode(p).map(|c| c.into_owned()).unwrap_or_else(|_| p.to_string());
        if seen.insert(p.clone()) {
            out.push(p);
        }
    }
    out
}

/// The picture names an RPG Maker event file shows (command 231, Show Picture).
pub fn shown_pictures(v: &Value, out: &mut BTreeSet<String>) {
    match v {
        Value::Object(o) => {
            if o.get("code").and_then(Value::as_i64) == Some(231) {
                if let Some(n) = o.get("parameters").and_then(|p| p[1].as_str()).filter(|n| !n.is_empty()) {
                    out.insert(n.to_string());
                }
            }
            o.values().for_each(|v| shown_pictures(v, out));
        }
        Value::Array(a) => a.iter().for_each(|v| shown_pictures(v, out)),
        _ => {}
    }
}

/// An RPG Maker image unscrambled: a 16-byte header of its own, then the first 16 bytes
/// of the file XORed with the key.
pub fn unscramble(bytes: &[u8], key: &[u8]) -> Option<Vec<u8>> {
    if bytes.len() < 32 || key.len() < 16 {
        return None;
    }
    let mut b = bytes[16..].to_vec();
    b.iter_mut().zip(&key[..16]).for_each(|(b, k)| *b ^= k);
    Some(b)
}

fn hex(s: &str) -> Option<Vec<u8>> {
    if s.len() < 32 || !s.is_ascii() {
        return None;
    }
    (0..s.len() / 2).map(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()).collect()
}

fn url_of(base: &str, path: &str) -> String {
    format!("{base}/{}", path.split('/').map(|s| urlencoding::encode(s).into_owned()).collect::<Vec<_>>().join("/"))
}

async fn json_at(http: &reqwest::Client, url: &str) -> Option<Value> {
    let b = http.get(url).send().await.ok()?.error_for_status().ok()?.bytes().await.ok()?;
    serde_json::from_slice(b.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&b)).ok()
}

/// What to fetch for this game, or None when it is neither, or names no image.
pub async fn find(http: &reqwest::Client, play_url: &str, log: &Log) -> Result<Option<Plan>> {
    let base = base_of(play_url);
    let html = http.get(play_url).send().await?.error_for_status()?.bytes().await?;
    let html = String::from_utf8_lossy(&html).into_owned();
    if html.contains("tw-storydata") {
        let names = tokio::task::spawn_blocking(move || twine_images(&html)).await?;
        return Ok(planned(Kind::Twine, base, names, log));
    }
    if !regex::Regex::new(r"rpg_core\.js|rmmz_core\.js|js/plugins\.js|js/main\.js").unwrap().is_match(&html) {
        return Ok(None);
    }
    for base in [base.clone(), format!("{base}/www")] {
        let Some(sys) = json_at(http, &format!("{base}/data/System.json")).await else { continue };
        let key = (sys["hasEncryptedImages"].as_bool() == Some(true)).then(|| sys["encryptionKey"].as_str().and_then(hex)).flatten();
        let mz = html.contains("rmmz_core") || sys.get("advanced").is_some();
        let mut files = vec!["CommonEvents.json".to_string(), "Troops.json".to_string()];
        if let Some(Value::Array(maps)) = json_at(http, &format!("{base}/data/MapInfos.json")).await {
            files.extend(maps.iter().filter_map(|m| m["id"].as_u64()).take(MAX_MAPS).map(|id| format!("Map{id:03}.json")));
        }
        let mut names = BTreeSet::new();
        let gets: Vec<_> = files
            .into_iter()
            .map(|f| {
                let (http, url) = (http.clone(), format!("{base}/data/{f}"));
                async move { json_at(&http, &url).await }
            })
            .collect();
        let mut gets = std::pin::pin!(futures::stream::iter(gets).buffer_unordered(8));
        while let Some(v) = gets.next().await {
            if let Some(v) = v {
                shown_pictures(&v, &mut names);
            }
        }
        let ext = match (&key, mz) {
            (None, _) => "png",
            (_, true) => "png_",
            (_, false) => "rpgmvp",
        };
        let names = names.into_iter().map(|n| format!("img/pictures/{n}.{ext}")).collect();
        return Ok(planned(Kind::Rpgm { key, mz }, base, names, log));
    }
    Ok(None)
}

/// The images to try, in order: one or two of each series first (art::spread), then the
/// rest, evenly over the list. Numbered scenes (r0514, r1427) look like one series: The
/// Busty Elf Wife named 259 and 9 were tried.
fn order(all: &[Art]) -> Vec<String> {
    let mut paths: Vec<String> = spread(all, TRY).into_iter().map(|a| a.path).collect();
    let had: std::collections::HashSet<&str> = paths.iter().map(String::as_str).collect();
    let mut rest: Vec<(f64, String)> = all
        .iter()
        .filter(|a| !had.contains(a.path.as_str()) && scene_name(&a.path))
        .enumerate()
        // steps of the golden ratio: any first part of it is spread over the whole
        .map(|(i, a)| ((i as f64 * 0.618_033_988_75).fract(), a.path.clone()))
        .collect();
    rest.sort_by(|a, b| a.0.total_cmp(&b.0));
    paths.extend(rest.into_iter().map(|r| r.1));
    paths.truncate(TRY);
    paths
}

fn planned(kind: Kind, base: String, names: Vec<String>, log: &Log) -> Option<Plan> {
    let all: Vec<Art> = names.into_iter().map(|path| Art { path, w: 0, h: 0 }).collect();
    let paths = order(&all);
    log(format!("[art] {}: {} images named, up to {} to try", if kind == Kind::Twine { "Twine" } else { "RPG Maker" }, all.len(), paths.len()));
    (!paths.is_empty()).then_some(Plan { kind, base, paths })
}

enum Got {
    Scene(Box<Grab>),
    /// a layer, too small, upright, a card of text, or no image
    NoScene,
    Missing,
}

fn read(bytes: Vec<u8>, path: &str, kind: &Kind) -> Got {
    let plain = match kind {
        Kind::Rpgm { key: Some(k), .. } if !path.ends_with(".png") => unscramble(&bytes, k),
        _ => Some(bytes),
    };
    let Some(img) = plain.and_then(|b| picture(&b)) else { return Got::NoScene };
    let (w, h) = (img.width(), img.height());
    if w < MIN_W || h < MIN_H || !(1.2..=2.4).contains(&(w as f64 / h as f64)) || (crate::ocr::available() && crate::ocr::text_heavy(&img)) {
        return Got::NoScene;
    }
    let mut jpeg = Vec::new();
    match image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 92).encode_image(&img) {
        Ok(()) => Got::Scene(Box::new(Grab { image: img, jpeg })),
        Err(_) => Got::NoScene,
    }
}

async fn get(http: reqwest::Client, base: String, path: String, kind: Kind) -> (String, Got) {
    let bytes = async {
        let r = http.get(url_of(&base, &path)).send().await.ok()?;
        Some(if r.status().is_success() { r.bytes().await.ok().map(|b| b.to_vec()) } else { None })
    }
    .await;
    let got = match bytes {
        Some(Some(b)) => {
            let (p, k) = (path.clone(), kind);
            tokio::task::spawn_blocking(move || read(b, &p, &k)).await.unwrap_or(Got::NoScene)
        }
        // refused by the CDN: missing; no answer at all: left out, not repaired
        Some(None) => Got::Missing,
        None => Got::NoScene,
    };
    (path, got)
}

fn keep(strip: &mut Strip, path: String, g: Grab, quiet: &Log) {
    let info = ShotInfo { clean: true, cg: true, place: Some(path.clone()), meta: Some(serde_json::json!({ "art": path })), ..Default::default() };
    strip.add(g, info, quiet);
}

/// The plan's images into `strip`, until WANT distinct scenes. `repair`: missing ones are
/// copied from the original. How many files that restored.
pub async fn fetch(http: &reqwest::Client, plan: &Plan, repair: Option<(&Api, u64)>, strip: &mut Strip, stop: &std::sync::atomic::AtomicBool, log: &Log) -> usize {
    let quiet: Log = std::sync::Arc::new(|_| {});
    let (mut tried, mut scenes, mut missing, mut restored) = (0, 0, 0, 0);
    // the original answers nothing of use twice in a row: no longer asked
    let mut dry = 0;
    for chunk in plan.paths.chunks(CHUNK) {
        if strip.shots.len() >= WANT || stop.load(std::sync::atomic::Ordering::Relaxed) {
            break;
        }
        tried += chunk.len();
        let mut lost = Vec::new();
        let gets: Vec<_> = chunk.iter().map(|p| get(http.clone(), plan.base.clone(), p.clone(), plan.kind.clone())).collect();
        let mut gets = std::pin::pin!(futures::stream::iter(gets).buffered(8));
        while let Some((path, got)) = gets.next().await {
            match got {
                Got::Scene(g) => {
                    scenes += 1;
                    keep(strip, path, *g, &quiet);
                }
                Got::Missing => lost.push(path),
                Got::NoScene => {}
            }
        }
        missing += lost.len();
        let Some((api, game_id)) = repair.filter(|_| dry < 2 && !lost.is_empty()) else { continue };
        let before = restored;
        for batch in lost.chunks(REPAIR_BATCH) {
            if stop.load(std::sync::atomic::Ordering::Relaxed) {
                break;
            }
            let r = match api.repair(game_id, batch, None).await {
                Ok(r) => r,
                Err(e) => {
                    log(format!("[art] repair: {e:#}"));
                    dry += 1;
                    if dry >= 2 {
                        break;
                    }
                    continue;
                }
            };
            for path in batch.iter().filter(|p| r.fixed.contains(p)) {
                restored += 1;
                let b64 = match r.files.get(path).and_then(|f| f["base64"].as_str()) {
                    Some(b) => Some(b.to_string()),
                    // too big to come with the answer: from storage (the CDN remembers its 404)
                    None => api.file(game_id, path).await.ok().map(|f| f.base64),
                };
                let Some(bytes) = b64.and_then(|b| base64::engine::general_purpose::STANDARD.decode(b).ok()) else { continue };
                let (p, k) = (path.clone(), plan.kind.clone());
                if let Ok(Got::Scene(g)) = tokio::task::spawn_blocking(move || read(bytes, &p, &k)).await {
                    scenes += 1;
                    keep(strip, path.clone(), *g, &quiet);
                }
            }
        }
        if restored == before {
            dry += 1;
        } else {
            dry = 0;
        }
    }
    log(format!("[art] {tried} tried: {scenes} full scenes, {} distinct; {missing} missing on our CDN, {restored} restored from the original", strip.shots.len()));
    restored
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_twine_page_names_its_images() {
        let html = r#"<tw-storydata>&lt;img src=&quot;img\eva\kiss 2.png&quot;&gt; [img[images/act/a.jpg]] [img[Alt|b/c.webp][Next]]
            &amp;lt;img src=&amp;quot;./x/d.gif&amp;quot;&amp;gt; url("media/e.jpg") ["f1.png","f2.png"]
            &lt;img src=&quot;https://other.com/y.png&quot;&gt; 'images/' + $n + '/z.png' "img/$who.png" [img[images/act/a.jpg]]"#;
        assert_eq!(twine_images(html), vec!["img/eva/kiss 2.png", "images/act/a.jpg", "b/c.webp", "x/d.gif", "media/e.jpg", "f1.png", "f2.png"]);
    }

    #[test]
    fn numbered_scenes_are_all_tried() {
        let all: Vec<Art> = (0..200).map(|i| Art { path: format!("img/pictures/r{i:04}.png"), w: 0, h: 0 }).collect();
        let o = order(&all);
        assert_eq!(o.iter().collect::<std::collections::HashSet<_>>().len(), 200);
        // the first ones already reach over the whole list
        let ns: Vec<u32> = o[..12].iter().map(|p| p[14..18].parse().unwrap()).collect();
        assert!(ns.iter().any(|n| *n < 50) && ns.iter().any(|n| *n >= 150));
    }

    #[test]
    fn rpg_maker_pictures_are_read_from_events() {
        let v = serde_json::json!({"events": [null, {"pages": [{"list": [
            {"code": 231, "parameters": [1, "cg 1", 0]}, {"code": 101, "parameters": ["Face"]}, {"code": 231, "parameters": [1, "", 0]}]}]}]});
        let mut s = BTreeSet::new();
        shown_pictures(&v, &mut s);
        assert_eq!(s.into_iter().collect::<Vec<_>>(), vec!["cg 1"]);
    }

    #[test]
    fn a_scrambled_picture_is_read_back() {
        let key = hex("d41d8cd98f00b204e9800998ecf8427e").unwrap();
        let plain: Vec<u8> = (0..64).collect();
        let mut file = vec![0u8; 16];
        file.extend(plain.iter().enumerate().map(|(i, b)| if i < 16 { b ^ key[i] } else { *b }));
        assert_eq!(unscramble(&file, &key).unwrap(), plain);
        assert_eq!(url_of("https://x/g", "img/a b/ü.png"), "https://x/g/img/a%20b/%C3%BC.png");
    }
}
