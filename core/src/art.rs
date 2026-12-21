//! A Ren'Py web build's own art, fetched instead of played. Its game.zip (2-85 MB on
//! the CDN) holds `game/renpyweb_remote_files.txt`: every image the web build downloads
//! on demand, with its size, served next to index.html under `game/`. The full-screen
//! ones are the game's scenes and CGs: a spread sample of them is fetched and chosen
//! from like a run's shots (no dialogue box, no transition, no frame around them).
//! 217 of the 331 games uploaded Dec 6-15 had the list (median ~1,800 full-screen
//! images, 7 to ~56,000). Games without it are played.

use crate::player::strip::{ShotInfo, Strip};
use crate::tab::Grab;
use crate::Log;
use anyhow::{anyhow, Result};
use std::collections::{BTreeMap, HashMap};
use std::io::Read;

/// The list inside game.zip.
const LIST: &str = "game/renpyweb_remote_files.txt";
/// The biggest game.zip downloaded for its list (the largest seen: 85 MB).
const MAX_ZIP: u64 = 200 << 20;
/// Images fetched for the choice at most.
pub const FETCH: usize = 160;
/// Distinct pictures that are enough to choose 15 from: the fetch stops there. Each is
/// analysed by the local models at 1.5-7 s; up to 160 took 2.5-15 min a game.
pub const WANT: usize = 60;
/// A layer, not a picture: this share of its pixels (partly) transparent.
const SEE_THROUGH: f64 = 0.02;

/// One image of the list: its path under `game/` and its size.
#[derive(Debug, Clone, PartialEq)]
pub struct Art {
    pub path: String,
    pub w: u32,
    pub h: u32,
}

/// The list's text: a path line, then "image W,H" (or "music", "voice" with no size).
pub fn parse_list(text: &str) -> Vec<Art> {
    let lines: Vec<&str> = text.lines().collect();
    let mut out = Vec::new();
    for pair in lines.chunks(2) {
        let [path, kind] = pair else { continue };
        let Some(size) = kind.strip_prefix("image ") else { continue };
        let mut it = size.trim().split(',').map(|v| v.trim().parse::<u32>().ok());
        if let (Some(Some(w)), Some(Some(h))) = (it.next(), it.next()) {
            out.push(Art { path: path.trim().to_string(), w, h });
        }
    }
    out
}

/// Folder or file-name words of what is not a scene: the UI, buttons, maps, overlays.
const NOT_SCENE: &[&str] = &[
    "gui", "ui", "menu", "menus", "button", "buttons", "icon", "icons", "hover", "idle", "insensitive", "selected", "ground",
    "logo", "splash", "splashscreen", "title", "placeholder", "_placeholders", "map", "maps", "overlay", "overlays", "effect",
    "effects", "frame", "frames", "textbox", "namebox", "bar", "bars", "slider", "cursor", "mouse", "transition", "transitions",
    "mask", "masks", "particles", "credits", "patreon", "disclaimer", "bg", "bgs", "background", "backgrounds",
];

/// Folder words of the art a gallery wants first: CGs, events, a game's own gallery.
const SCENE_FIRST: &[&str] = &["cg", "cgs", "gallery", "event", "events", "scene", "scenes", "h", "sex", "special"];

fn words(s: &str) -> Vec<String> {
    s.to_lowercase().split(|c: char| !c.is_ascii_alphanumeric() && c != '_').filter(|w| !w.is_empty()).map(String::from).collect()
}

/// A file name less its trailing numbers: frames of one animation, one series of a
/// scene ("ripple5", "intimate3g", "anim_12") share it.
fn series(path: &str) -> String {
    let (dir, file) = path.rsplit_once('/').unwrap_or(("", path));
    let stem = file.rsplit_once('.').map(|s| s.0).unwrap_or(file);
    let base: String = stem.trim_end_matches(|c: char| c.is_ascii_digit() || c == '_' || c == '-' || c == ' ').to_lowercase();
    format!("{dir}/{base}")
}

/// The game's screen size: the commonest size of the large images.
pub fn screen_size(list: &[Art]) -> Option<(u32, u32)> {
    let mut n: HashMap<(u32, u32), usize> = HashMap::new();
    for a in list.iter().filter(|a| a.w >= 640 && a.h >= 360) {
        let r = a.w as f64 / a.h as f64;
        if (1.2..=2.4).contains(&r) {
            *n.entry((a.w, a.h)).or_default() += 1;
        }
    }
    n.into_iter().max_by_key(|(s, c)| (*c, s.0)).map(|(s, _)| s)
}

/// Up to `n` full-screen scenes, spread over the game: one per series, the folders
/// taken in turn (CG / gallery / event folders first), each folder's series from its
/// middle outwards; then a second image of the series where there are few. Stable for
/// one list (no randomness: a re-run picks the same).
pub fn sample(list: &[Art], n: usize) -> Vec<Art> {
    let Some((w, h)) = screen_size(list) else { return Vec::new() };
    let scenes = list
        .iter()
        .filter(|a| a.w == w && a.h == h)
        .cloned()
        .collect::<Vec<_>>();
    spread(&scenes, n)
}

/// No word of the path says UI, layer or background.
pub fn scene_name(path: &str) -> bool {
    !words(path).iter().any(|x| NOT_SCENE.contains(&x.as_str()))
}

/// `sample`'s spread over folders and series, of images whose size may not be known.
pub fn spread(list: &[Art], n: usize) -> Vec<Art> {
    let scenes: Vec<&Art> = list
        .iter()
        .filter(|a| scene_name(&a.path))
        .collect();
    // folder -> series -> images
    let mut by_dir: BTreeMap<String, BTreeMap<String, Vec<&Art>>> = BTreeMap::new();
    for a in scenes {
        let dir = a.path.rsplit_once('/').map(|s| s.0).unwrap_or("").to_string();
        by_dir.entry(dir).or_default().entry(series(&a.path)).or_default().push(a);
    }
    let first = |d: &str| words(d).iter().any(|x| SCENE_FIRST.contains(&x.as_str()));
    let mut dirs: Vec<(&String, Vec<Vec<&Art>>)> = by_dir
        .iter()
        .map(|(d, s)| {
            let mut v: Vec<Vec<&Art>> = s.values().cloned().collect();
            // middle out: the folder's start and end are often its title cards
            let mid = v.len() / 2;
            let mut order: Vec<usize> = Vec::with_capacity(v.len());
            for k in 0..v.len() {
                let i = if k % 2 == 0 { mid + k / 2 } else { mid.wrapping_sub(k / 2 + 1) };
                if i < v.len() {
                    order.push(i);
                }
            }
            for i in 0..v.len() {
                if !order.contains(&i) {
                    order.push(i);
                }
            }
            let mut taken: Vec<Option<Vec<&Art>>> = v.drain(..).map(Some).collect();
            (d, order.into_iter().filter_map(|i| taken[i].take()).collect())
        })
        .collect();
    dirs.sort_by_key(|(d, _)| !first(d));
    let mut out: Vec<Art> = Vec::new();
    // pass 0: an image from the middle of each series; pass 1: one more where a series is long
    for pass in 0..2 {
        let mut idx = vec![0usize; dirs.len()];
        loop {
            let mut any = false;
            for (k, (_, ser)) in dirs.iter().enumerate() {
                if out.len() >= n {
                    return out;
                }
                let Some(s) = ser.get(idx[k]) else { continue };
                idx[k] += 1;
                any = true;
                let pick = match pass {
                    0 => s.get(s.len() / 2),
                    _ if s.len() >= 4 => s.get(s.len() / 4),
                    _ => None,
                };
                if let Some(a) = pick {
                    out.push((*a).clone());
                }
            }
            if !any {
                break;
            }
        }
    }
    out
}

/// The game folder's base URL (play_url less its index.html).
pub fn base_of(play_url: &str) -> String {
    let u = play_url.split(['?', '#']).next().unwrap_or(play_url);
    match u.rsplit_once('/') {
        Some((b, last)) if last.contains('.') || last.is_empty() => b.to_string(),
        _ => u.trim_end_matches('/').to_string(),
    }
}

/// The game's list of web-downloaded images, or None when it is no Ren'Py web build
/// with one (no game.zip, too big, or all its images inside the zip).
pub async fn list(http: &reqwest::Client, play_url: &str) -> Result<Option<Vec<Art>>> {
    let url = format!("{}/game.zip", base_of(play_url));
    let head = http.head(&url).send().await?;
    if !head.status().is_success() {
        return Ok(None);
    }
    if head.content_length().unwrap_or(0) > MAX_ZIP {
        return Ok(None);
    }
    let bytes = http.get(&url).send().await?.error_for_status()?.bytes().await?;
    let text = tokio::task::spawn_blocking(move || -> Result<Option<String>> {
        let mut z = zip::ZipArchive::new(std::io::Cursor::new(bytes))?;
        let Ok(mut f) = z.by_name(LIST) else { return Ok(None) };
        let mut s = String::new();
        f.read_to_string(&mut s)?;
        Ok(Some(s))
    })
    .await??;
    Ok(text.map(|t| parse_list(&t)))
}

/// The image decoded, or None when it is a see-through layer (a sprite or an overlay at
/// screen size, not a picture of its own).
pub fn picture(bytes: &[u8]) -> Option<image::DynamicImage> {
    let img = image::load_from_memory(bytes).ok()?;
    if img.color().has_alpha() {
        let rgba = img.to_rgba8();
        let total = (rgba.width() as usize * rgba.height() as usize).max(1);
        let clear = rgba.pixels().filter(|p| p.0[3] < 250).count();
        if clear as f64 / total as f64 > SEE_THROUGH {
            return None;
        }
    }
    Some(image::DynamicImage::ImageRgb8(img.to_rgb8()))
}

/// The sample fetched into `strip` (its dupe and blank checks apply) at 8 at a time, until
/// WANT distinct ones are in (the sample's order is spread over the game's folders).
/// How many arrived as pictures.
pub async fn fetch(http: &reqwest::Client, play_url: &str, picks: &[Art], strip: &mut Strip, log: &Log) -> usize {
    use futures::StreamExt;
    let base = base_of(play_url);
    let gets = futures::stream::iter(picks.iter().cloned().map(|a| {
        let (http, url) = (http.clone(), format!("{base}/game/{}", a.path));
        async move {
            let bytes = http.get(&url).send().await.ok()?.error_for_status().ok()?.bytes().await.ok()?;
            tokio::task::spawn_blocking(move || {
                let img = picture(&bytes)?;
                // an info card (the settings help, a thank-you page) is no scene
                if crate::ocr::available() && crate::ocr::text_heavy(&img) {
                    return None;
                }
                let mut jpeg = Vec::new();
                image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 92).encode_image(&img).ok()?;
                Some((a, Grab { image: img, jpeg }))
            })
            .await
            .ok()
            .flatten()
        }
    }))
    .buffered(8);
    let mut gets = std::pin::pin!(gets);
    let (mut n, mut tried) = (0, 0);
    let before = strip.shots.len();
    let quiet: Log = std::sync::Arc::new(|_| {});
    // each into the strip as it comes (160 full-screen pictures held at once: ~1 GB)
    while let Some(got) = gets.next().await {
        tried += 1;
        let Some((a, g)) = got else { continue };
        n += 1;
        let info = ShotInfo { clean: true, cg: true, place: Some(a.path.clone()), meta: Some(serde_json::json!({ "art": a.path })), ..Default::default() };
        strip.add(g, info, &quiet);
        if strip.shots.len() - before >= WANT {
            break;
        }
    }
    log(format!("[art] {n} of {tried} fetched as pictures ({} in the sample), {} distinct", picks.len(), strip.shots.len() - before));
    n
}

/// The client for the game's files: the CDN turns images into AVIF (which the image
/// crate cannot read) for a request that does not say what it takes (Special Request
/// fetched 0 of 160).
pub fn client() -> Result<reqwest::Client> {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(reqwest::header::ACCEPT, reqwest::header::HeaderValue::from_static("image/webp,image/png,image/jpeg,*/*;q=0.1"));
    reqwest::Client::builder().timeout(std::time::Duration::from_secs(60)).default_headers(headers).build().map_err(|e| anyhow!("{e}"))
}

/// What to fetch for this game: Some(sample) when it is a Ren'Py web build with an image
/// list and full-screen scenes in it, None otherwise.
pub async fn plan(play_url: &str, log: &Log) -> Option<Vec<Art>> {
    find(play_url, log).await.unwrap_or_else(|e| {
        log(format!("[art] the image list: {e:#}"));
        None
    })
}

/// `plan`, with a failed download told apart from a game with no list.
pub async fn find(play_url: &str, log: &Log) -> Result<Option<Vec<Art>>> {
    let Some(all) = list(&client()?, play_url).await? else { return Ok(None) };
    let size = screen_size(&all);
    let picks = sample(&all, FETCH);
    log(format!(
        "[art] {} images listed, screen {}, {} to fetch",
        all.len(),
        size.map(|(w, h)| format!("{w}x{h}")).unwrap_or_else(|| "unknown".into()),
        picks.len()
    ));
    Ok((!picks.is_empty()).then_some(picks))
}

/// The game's art into `strip` (CLI `art`): Some(distinct) when it is a Ren'Py web build
/// with a list, a Twine or an RPG Maker game (nothing repaired); None when it has none.
pub async fn gather(play_url: &str, strip: &mut Strip, log: &Log) -> Result<Option<usize>> {
    let Some(picks) = find(play_url, log).await? else {
        let http = client()?;
        let Some(p) = crate::art_lists::find(&http, play_url, log).await? else {
            log("[art] no image list".into());
            return Ok(None);
        };
        strip.set_engine(p.kind.engine());
        crate::art_lists::fetch(&http, &p, None, strip, &Default::default(), log).await;
        return Ok(Some(strip.shots.len()));
    };
    fetch(&client()?, play_url, &picks, strip, log).await;
    Ok(Some(strip.shots.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn art(p: &str, w: u32, h: u32) -> Art {
        Art { path: p.into(), w, h }
    }

    #[test]
    fn the_list_is_read() {
        let l = parse_list("images/a.png\nimage 1920,1080\naudio/x.ogg\nmusic -\ngui/b.png\nimage 54,54\n");
        assert_eq!(l, vec![art("images/a.png", 1920, 1080), art("gui/b.png", 54, 54)]);
    }

    #[test]
    fn the_screen_is_the_commonest_large_size() {
        let mut l = vec![art("gui/x.png", 54, 54); 300];
        l.extend((0..10).map(|i| art(&format!("images/s{i}.png"), 1024, 768)));
        l.extend((0..3).map(|i| art(&format!("images/t{i}.png"), 1311, 1745)));
        assert_eq!(screen_size(&l), Some((1024, 768)));
    }

    #[test]
    fn ui_frames_and_other_sizes_are_left_out_and_folders_spread() {
        let mut l = Vec::new();
        for i in 0..40 {
            l.push(art(&format!("images/anim/ripple{i}.png"), 1920, 1080));
        }
        for d in ["mary", "jane", "cg"] {
            for i in 0..6 {
                l.push(art(&format!("images/{d}/scene_{d}_{i}a.png"), 1920, 1080));
                l.push(art(&format!("images/{d}/pose{i}.png"), 1920, 1080));
            }
        }
        l.push(art("gui/main_menu.png", 1920, 1080));
        l.push(art("images/bg/room.png", 1920, 1080));
        l.push(art("images/mary/sprite.png", 600, 1080));
        let s = sample(&l, 6);
        assert_eq!(s.len(), 6);
        // the CG folder first, then every folder in turn
        assert!(s[0].path.starts_with("images/cg/"));
        let dirs: std::collections::HashSet<&str> = s.iter().map(|a| a.path.rsplit_once('/').unwrap().0).collect();
        assert_eq!(dirs.len(), 4);
        // a 40-frame animation is one series: one image of it in the first pass
        assert_eq!(s.iter().filter(|a| a.path.contains("ripple")).count(), 1);
        assert!(s.iter().all(|a| !a.path.contains("gui/") && !a.path.contains("/bg/") && a.w == 1920));
    }

    #[test]
    fn the_base_is_the_game_folder() {
        assert_eq!(base_of("https://cdn.x.com/games/30/sp/index.html"), "https://cdn.x.com/games/30/sp");
        assert_eq!(base_of("https://cdn.x.com/games/30/sp/index.html?v=2"), "https://cdn.x.com/games/30/sp");
        assert_eq!(base_of("https://cdn.x.com/games/30/sp/"), "https://cdn.x.com/games/30/sp");
    }

    #[test]
    fn a_see_through_layer_is_no_picture() {
        let mut layer = image::RgbaImage::from_pixel(64, 36, image::Rgba([200, 100, 50, 255]));
        for x in 0..20 {
            for y in 0..36 {
                layer.put_pixel(x, y, image::Rgba([0, 0, 0, 0]));
            }
        }
        let png = |img: image::RgbaImage| {
            let mut b = Vec::new();
            image::DynamicImage::ImageRgba8(img).write_to(&mut std::io::Cursor::new(&mut b), image::ImageFormat::Png).unwrap();
            b
        };
        assert!(picture(&png(layer)).is_none());
        assert!(picture(&png(image::RgbaImage::from_pixel(64, 36, image::Rgba([200, 100, 50, 255])))).is_some());
    }
}
