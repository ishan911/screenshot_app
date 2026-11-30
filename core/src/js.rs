//! Scripts the player runs inside games, and the word lists it judges screens with.
//!
//! `js/screens.json` is generated from pghub_scrapper screens.py by
//! `browser-extension/tools/sync_screens_js.py` (the same strings the extension
//! uses): they were measured on real games there, so they are copied, never retyped.

use once_cell::sync::Lazy;
use serde_json::Value;

static SCREENS: Lazy<Value> =
    Lazy::new(|| serde_json::from_str(include_str!("../js/screens.json")).expect("js/screens.json is valid JSON"));

/// A script or Ren'Py snippet by its screens.py name (`RPGM_STATE_JS`, `RENPY_STATE`...).
pub fn script(name: &str) -> &'static str {
    SCREENS.get(name).and_then(Value::as_str).unwrap_or_else(|| panic!("no script {name} in js/screens.json"))
}

/// A word list (`NEXT_WORDS`, `STORY_WORDS`...), lower-case as stored.
pub fn words(name: &str) -> Vec<&'static str> {
    SCREENS
        .get(name)
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

/// Any other value (`SPOTS`, `NUDGES`, `IDLE_MOVES`...).
pub fn value(name: &str) -> &'static Value {
    SCREENS.get(name).unwrap_or(&Value::Null)
}

/// The panel's probe: tick count, visibility, RPG Maker's error box, view size.
pub const PROBE_JS: &str = r#"(() => {
  const e = document.getElementById('ErrorPrinter') || document.getElementById('errorPrinter');
  const t = e ? (e.innerText || '').trim() : '';
  return {
    ticks: window.__shotTicks ? window.__shotTicks() : -1,
    visible: document.visibilityState === 'visible',
    engineError: t && e.getBoundingClientRect().height > 0 ? t.slice(0, 200) : '',
    width: innerWidth, height: innerHeight, dpr: devicePixelRatio,
  };
})()"#;

/// A focus ring around the canvas would frame every shot.
pub const NO_OUTLINE_JS: &str = r#"addEventListener('DOMContentLoaded', () => { const s = document.createElement('style');
  s.textContent = 'canvas:focus, canvas:focus-visible { outline: none !important; }'; document.head.appendChild(s); });"#;

/// WebGL contexts keep their last frame (preserveDrawingBuffer), so the in-page change
/// check (tab.rs PEEK_JS) can read the canvas at any time: Ren'Py draws only when
/// something changes, and without this its canvas read back blank between draws (The
/// Awakening: 15 of 15 peeks blank). SCREENS_PEEK=0 leaves contexts as they are.
pub const PRESERVE_JS: &str = r#"(() => { try {
  if (HTMLCanvasElement.prototype.__preserve) return;
  const get = HTMLCanvasElement.prototype.getContext;
  HTMLCanvasElement.prototype.getContext = function (type, attrs) {
    if (type === 'webgl' || type === 'webgl2' || type === 'experimental-webgl') attrs = Object.assign({}, attrs || {}, { preserveDrawingBuffer: true });
    return get.call(this, type, attrs);
  };
  HTMLCanvasElement.prototype.__preserve = true;
} catch (e) {} })();"#;

/// The init scripts every game window gets (prepare, bench, try).
pub fn init_scripts() -> Vec<&'static str> {
    let mut v = vec![script("LIVENESS_JS"), script("FOCUS_JS"), NO_OUTLINE_JS];
    if std::env::var("SCREENS_PEEK").map(|v| v != "0").unwrap_or(true) {
        v.push(PRESERVE_JS);
    }
    v
}

/// The Ren'Py web build's own "≡" menu button would sit in every shot.
pub const RENPY_HIDE_MENU_JS: &str = r#"addEventListener('DOMContentLoaded', () => { const s = document.createElement('style');
  s.textContent = '#ContextContainer{display:none!important}'; document.head.appendChild(s); });"#;

#[cfg(test)]
mod tests {
    #[test]
    fn has_the_scripts_the_player_needs() {
        for name in ["LIVENESS_JS", "FOCUS_JS", "RENPY_STATE", "RPGM_STATE_JS", "DOM_LINKS_JS"] {
            assert!(!super::script(name).is_empty());
        }
        assert!(super::words("NEXT_WORDS").len() > 3);
    }
}

/// RPG Maker MV/MZ: hide every window (message, name box, choices, map name) and the
/// touch buttons for a screenshot; `RPGM_SHOW_UI_JS` puts them back. True when
/// something was hidden. (SceneManager._scene._windowLayer holds all windows.)
pub const RPGM_HIDE_UI_JS: &str = r#"(() => { try {
  const s = SceneManager._scene; if (!s) return false;
  const st = []; const hide = o => { if (o && o.visible) { o.visible = false; st.push(o); } };
  hide(s._windowLayer);
  ['_buttonArea', '_menuButton', '_cancelButton', '_pageupButton', '_pagedownButton', '_buttonGuide'].forEach(k => hide(s[k]));
  window.__screensHidden = st; return st.length > 0;
} catch (e) { return false; } })()"#;
pub const RPGM_SHOW_UI_JS: &str = "(() => { (window.__screensHidden || []).forEach(o => { o.visible = true; }); window.__screensHidden = []; return true; })()";

/// RPG Maker: where and who, for the shot's tags (map name, shown pictures).
pub const RPGM_TAGS_JS: &str = r#"(() => { try {
  const id = $gameMap.mapId(); const info = window.$dataMapInfos && $dataMapInfos[id];
  const pics = ($gameScreen._pictures || []).filter(p => p && p._name).map(p => p._name);
  return {map: id, name: info ? info.name : '', pics: pics, msg: !!($gameMessage && $gameMessage.isBusy())};
} catch (e) { return null; } })()"#;

/// HTML games (Twine, custom): side bars and menus out of the screenshot.
pub const HTML_HIDE_UI_JS: &str = r#"(() => { if (document.getElementById('__screens_hide')) return true;
  const s = document.createElement('style'); s.id = '__screens_hide';
  s.textContent = '#ui-bar, #ui-dialog, #ui-overlay, #menu, tw-sidebar, .sidebar, #sidebar, #story-menu, .menu-bar, #toolbar { visibility: hidden !important; }';
  document.head.appendChild(s); return true; })()"#;
pub const HTML_SHOW_UI_JS: &str = "(() => { const s = document.getElementById('__screens_hide'); if (s) s.remove(); return true; })()";

/// Wait until the page has drawn twice (a hidden window must be gone from the frame).
pub const TWO_FRAMES_JS: &str = "new Promise(r => requestAnimationFrame(() => requestAnimationFrame(() => r(true))))";
