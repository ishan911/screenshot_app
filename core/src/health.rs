//! The smoke test a human tester runs before playing: did the game's page load at
//! all? A 404 / 403 / 5xx page, a server or browser error page, or a page with nothing
//! on it is not a game to play: the run ends with what is wrong, nothing is uploaded,
//! and the queue does not retry it. None of the published game-testing agents checks
//! this (they assume the game started); every human tester does. See bsfg
//! spec/browser-screens.md, "The tester".

use crate::monitor::Monitor;
use crate::tab::GameTab;
use once_cell::sync::Lazy;
use serde_json::Value;
use std::time::{Duration, Instant};

/// Words of a server's or browser's error page (not a game's own "error" text, which
/// comes with art and a canvas around it: the length and canvas checks keep it out).
static ERROR_PAGE: Lazy<regex::Regex> = Lazy::new(|| {
    regex::Regex::new(
        r"(?i)\b(404|403|500|502|503)\b|not found|file not found|forbidden|access denied|internal server error|bad gateway|service unavailable|this site can.?t be reached|index of /|please enable javascript",
    )
    .unwrap()
});

/// What the page shows, read in one evaluate.
pub const PAGE_JS: &str = r#"(() => {
  const b = document.body;
  const text = b ? (b.innerText || '').trim() : '';
  return {
    text: text.slice(0, 2000),
    length: text.length,
    canvas: document.querySelectorAll('canvas').length,
    frames: document.querySelectorAll('iframe, embed, object').length,
    controls: document.querySelectorAll('a, button, input, [onclick], [role=button]').length,
    title: document.title || '',
  };
})()"#;

/// An error page by its text: short, no canvas or embedded frame, error words.
pub fn error_page(page: &Value) -> Option<String> {
    let text = page["text"].as_str().unwrap_or("");
    let length = page["length"].as_u64().unwrap_or(text.len() as u64);
    let title = page["title"].as_str().unwrap_or("");
    let has_game = page["canvas"].as_u64().unwrap_or(0) > 0 || page["frames"].as_u64().unwrap_or(0) > 0;
    if has_game || length >= 300 {
        return None;
    }
    let both = format!("{title} {text}");
    ERROR_PAGE.find(&both).map(|_| {
        let first = both.split_whitespace().take(12).collect::<Vec<_>>().join(" ");
        first.chars().take(100).collect()
    })
}

/// Why this page is not a game to play, or None.
pub async fn check(tab: &GameTab, monitor: &Monitor, url: &str) -> Option<String> {
    // the page's own status, as soon as the browser has it
    let end = Instant::now() + Duration::from_secs(20);
    let mut status = None;
    while Instant::now() < end {
        status = monitor.document_status(url);
        if status.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    if let Some(s) = status.filter(|s| *s >= 400) {
        return Some(match s {
            404 => "the game page answers 404: no game at this address".into(),
            403 => "the game page answers 403: access denied".into(),
            s => format!("the game page answers HTTP {s}"),
        });
    }
    // a 200 that is an error page all the same (a CDN's or a host's)
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let page = tab.eval(PAGE_JS, false).await.unwrap_or_default();
    if let Some(what) = error_page(&page) {
        return Some(format!("the game page is an error page: \"{what}\""));
    }
    None
}

/// A folder URL (no file name): the address a human tries next.
pub fn index_variant(url: &str) -> Option<String> {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let last = path.rsplit('/').next().unwrap_or("");
    (!last.contains('.')).then(|| format!("{}/index.html", path.trim_end_matches('/')))
}

/// HEAD (then GET) on a candidate URL: 2xx means there is something there.
pub async fn exists(url: &str) -> bool {
    let client = reqwest::Client::builder().timeout(Duration::from_secs(15)).build();
    let Ok(client) = client else { return false };
    match client.head(url).send().await {
        Ok(r) if r.status().is_success() => true,
        Ok(r) if r.status().as_u16() == 405 => client.get(url).send().await.map(|r| r.status().is_success()).unwrap_or(false),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn knows_an_error_page() {
        let p = json!({ "text": "404\nFile Not Found", "length": 18, "canvas": 0, "frames": 0, "title": "" });
        assert!(error_page(&p).unwrap().contains("404"));
        let p = json!({ "text": "Access Denied", "length": 13, "canvas": 0, "frames": 0, "title": "403 Forbidden" });
        assert!(error_page(&p).is_some());
    }

    #[test]
    fn a_game_is_not_an_error_page() {
        // a game whose own text says "error", with its canvas
        let p = json!({ "text": "Error: Failed to load img/x.png", "length": 31, "canvas": 1, "frames": 0, "title": "My Game" });
        assert_eq!(error_page(&p), None);
        // a long story page that mentions 404 somewhere
        let long = "Chapter 1. ".repeat(40) + "room 404";
        let p = json!({ "text": long, "length": long.len(), "canvas": 0, "frames": 0, "title": "" });
        assert_eq!(error_page(&p), None);
        let p = json!({ "text": "Start\nLoad\nOptions", "length": 18, "canvas": 0, "frames": 0, "title": "Dating Sim" });
        assert_eq!(error_page(&p), None);
    }

    #[test]
    fn index_for_a_folder_only() {
        assert_eq!(index_variant("https://cdn.x/games/f95-pending/280971").as_deref(), Some("https://cdn.x/games/f95-pending/280971/index.html"));
        assert_eq!(index_variant("https://cdn.x/games/30/a/index.html"), None);
        assert_eq!(index_variant("https://cdn.x/games/30/a/").as_deref(), Some("https://cdn.x/games/30/a/index.html"));
    }
}
