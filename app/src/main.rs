//! bsfg Screens, the desktop app: the screens-core engine behind a window. The window
//! lists the site's games (fewest screenshots first), shows the workers playing, and
//! takes the admin's picks; the engine loops with no input. The token is in the OS
//! keychain; the rest of the settings in the app's config folder.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use anyhow::{anyhow, Context, Result};
use screens_core::api::{Api, GamePage};
use screens_core::chrome;
use screens_core::images::{self, ImageQueue};
use screens_core::worker::{self, Runner};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_deep_link::DeepLinkExt;
use tokio::sync::Mutex;

const KEYRING_SERVICE: &str = "bsfg-screens";

#[derive(Clone, Serialize, Deserialize)]
struct Config {
    server: String,
    #[serde(default)]
    user: Option<String>,
    #[serde(default = "default_minutes")]
    minutes: u64,
    #[serde(default = "default_keep")]
    keep: u32,
    /// None: automatic
    #[serde(default)]
    workers: Option<usize>,
    /// the most memory the games may take together, GB (None: half of the machine's)
    #[serde(default)]
    memory_limit_gb: Option<f64>,
    #[serde(default)]
    show: bool,
    #[serde(default = "yes")]
    jev: bool,
    #[serde(default = "yes")]
    claude: bool,
    #[serde(default = "yes")]
    doctor: bool,
    #[serde(default = "yes")]
    namer: bool,
    #[serde(default)]
    autostart: bool,
    /// choose galleries with the local vision models and Claude (on by default)
    #[serde(default = "yes")]
    curate: bool,
    /// no idle sleep while games play (on by default)
    #[serde(default = "yes")]
    keep_awake: bool,
    /// play in segments: the opening, then 3 later parts (on by default)
    #[serde(default = "yes")]
    segments: bool,
    /// a Ren'Py web build's own art fetched after a 3-minute play (on by default)
    #[serde(default = "yes")]
    art_first: bool,
    /// games per Chrome (None: automatic, 2)
    #[serde(default)]
    games_per_chrome: Option<usize>,
    /// Claude model for direct calls (None: claude-sonnet-5-5)
    #[serde(default)]
    claude_model: Option<String>,
}

fn default_minutes() -> u64 {
    5
}
fn default_keep() -> u32 {
    15
}
fn yes() -> bool {
    true
}

impl Default for Config {
    fn default() -> Self {
        serde_json::from_value(json!({ "server": "" })).unwrap()
    }
}

struct Inner {
    config: Config,
    api: Option<Api>,
    runner: Option<Arc<Runner>>,
    run_task: Option<tokio::task::JoinHandle<()>>,
}

struct App {
    inner: Mutex<Inner>,
    /// held while a runner starts: Start and Images only pressed together make one
    starting: Mutex<()>,
    /// the "Images only" queue, saved in the app's folder
    images: Arc<ImageQueue>,
    dir: PathBuf,
}

impl App {
    fn config_path(&self) -> PathBuf {
        self.dir.join("config.json")
    }

    fn save(&self, c: &Config) -> Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        std::fs::write(self.config_path(), serde_json::to_vec_pretty(c)?)?;
        Ok(())
    }

    fn settings(c: &Config) -> worker::Settings {
        worker::Settings {
            ai_keys: screens_core::ai_client::Keys { jev: ai_key("typesafe"), anthropic: ai_key("anthropic"), model: c.claude_model.clone() },
            minutes: c.minutes,
            keep: c.keep,
            workers: c.workers,
            memory_limit_gb: c.memory_limit_gb,
            show: c.show,
            jev: c.jev,
            claude: c.claude,
            doctor: c.doctor,
            namer: c.namer,
            curate: c.curate,
            keep_awake: c.keep_awake,
            segments: c.segments,
            art_first: c.art_first,
            games_per_chrome: c.games_per_chrome,
            ..Default::default()
        }
    }
}

/// This machine's own AI keys, in the keychain (never config.json): "typesafe" / "anthropic".
fn ai_key(kind: &str) -> Option<String> {
    keyring::Entry::new(KEYRING_SERVICE, &format!("ai-{kind}")).ok()?.get_password().ok().filter(|k| !k.is_empty())
}

fn ai_kind(kind: &str) -> Result<&'static str, String> {
    match kind {
        "jev" | "typesafe" => Ok("typesafe"),
        "claude" | "anthropic" => Ok("anthropic"),
        _ => Err(format!("unknown key {kind}")),
    }
}

#[tauri::command]
async fn save_ai_key(app: State<'_, App>, kind: String, key: String) -> Result<(), String> {
    let kind = ai_kind(&kind)?;
    keyring::Entry::new(KEYRING_SERVICE, &format!("ai-{kind}")).and_then(|e| e.set_password(key.trim())).map_err(err)?;
    refresh_runner_keys(&app).await;
    // a new key: Claude, if off for the account, is tried again on its next call
    screens_core::ai_client::claude_recheck();
    Ok(())
}

#[tauri::command]
async fn remove_ai_key(app: State<'_, App>, kind: String) -> Result<(), String> {
    let kind = ai_kind(&kind)?;
    if let Ok(e) = keyring::Entry::new(KEYRING_SERVICE, &format!("ai-{kind}")) {
        let _ = e.delete_credential();
    }
    refresh_runner_keys(&app).await;
    Ok(())
}

/// One tiny call with the saved key: "ok" or the error, for Settings' Test.
#[tauri::command]
async fn test_ai_key(app: State<'_, App>, kind: String) -> Result<String, String> {
    let (api, model) = {
        let inner = app.inner.lock().await;
        (inner.api.clone().ok_or("not connected")?, inner.config.claude_model.clone())
    };
    let keys = screens_core::ai_client::Keys { jev: ai_key("typesafe"), anthropic: ai_key("anthropic"), model };
    let client = screens_core::ai_client::AiClient::new(api, keys);
    client.test(if ai_kind(&kind)? == "typesafe" { "jev" } else { "claude" }).await.map_err(|e| format!("{e:#}"))
}

/// Games that start from now on use the new keys.
async fn refresh_runner_keys(app: &App) {
    let inner = app.inner.lock().await;
    if let Some(r) = &inner.runner {
        *r.settings.lock().unwrap() = App::settings(&inner.config);
    }
}

fn token_for(server: &str) -> Option<String> {
    keyring::Entry::new(KEYRING_SERVICE, server).ok()?.get_password().ok()
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// What the window needs to draw itself.
#[tauri::command]
async fn load(app: State<'_, App>) -> Result<Value, String> {
    let inner = app.inner.lock().await;
    Ok(json!({
        "config": inner.config,
        "connected": inner.api.is_some(),
        "running": inner.runner.as_ref().map(|r| !r.stop.load(Ordering::Relaxed)).unwrap_or(false),
        // running for the images queue alone: no game is played
        "images_only": inner.runner.as_ref().map(|r| !r.play.load(Ordering::Relaxed)).unwrap_or(false),
        "paused": inner.runner.as_ref().map(|r| r.paused.load(Ordering::Relaxed)).unwrap_or(false),
        "version": env!("CARGO_PKG_VERSION"),
        // whether this machine has its own keys (never the keys themselves)
        "ai_keys": { "jev": ai_key("typesafe").is_some(), "claude": ai_key("anthropic").is_some() },
    }))
}

async fn do_connect(app: &App, server: &str, token: &str) -> Result<Value> {
    let server = server.trim().trim_end_matches('/').to_string();
    if !server.starts_with("http") {
        return Err(anyhow!("the server must start with https://"));
    }
    let api = Api::new(&server, token.trim())?;
    let me = api.me().await.context("the server did not accept the token")?;
    keyring::Entry::new(KEYRING_SERVICE, &server)?.set_password(token.trim())?;
    let mut inner = app.inner.lock().await;
    inner.config.server = server;
    inner.config.user = me["user"]["name"].as_str().map(str::to_string);
    app.save(&inner.config)?;
    inner.api = Some(api);
    Ok(me)
}

#[tauri::command]
async fn connect(app: State<'_, App>, server: String, token: String) -> Result<Value, String> {
    do_connect(&app, &server, &token).await.map_err(err)
}

#[tauri::command]
async fn disconnect(app: State<'_, App>) -> Result<(), String> {
    let mut inner = app.inner.lock().await;
    if let Ok(e) = keyring::Entry::new(KEYRING_SERVICE, &inner.config.server) {
        let _ = e.delete_credential();
    }
    inner.api = None;
    inner.config.user = None;
    app.save(&inner.config).map_err(err)
}

async fn api(app: &App) -> Result<Api, String> {
    app.inner.lock().await.api.clone().ok_or_else(|| "Not connected: connect from the admin's Screens app page.".to_string())
}

/// The games list: query params as the server takes them (sort, dir, q, engine, ...).
#[tauri::command]
async fn games(app: State<'_, App>, query: Vec<(String, String)>) -> Result<GamePage, String> {
    let api = api(&app).await?;
    let q: Vec<(&str, String)> = query.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
    // "preparing" passes through as is: the window waits and asks again
    api.games(&q).await.map_err(|e| if e.downcast_ref::<screens_core::api::Preparing>().is_some() { "preparing".to_string() } else { e.to_string() })
}

#[tauri::command]
async fn queue(app: State<'_, App>, ids: Vec<u64>) -> Result<u64, String> {
    api(&app).await?.queue(&ids).await.map_err(err)
}

/// Play these next on this machine, before the queue.
#[tauri::command]
async fn play_now(app_handle: AppHandle, app: State<'_, App>, ids: Vec<u64>) -> Result<(), String> {
    start_runner(&app_handle, &app, true).await.map_err(err)?;
    let runner = app.inner.lock().await.runner.clone().ok_or("could not start")?;
    // a game already waiting is not added twice (Play now pressed again)
    let mut local = runner.local.lock().unwrap();
    for id in ids.into_iter().rev() {
        if !local.contains(&id) {
            local.push(id);
        }
    }
    Ok(())
}

/// "Images only": these games' own art fetched with no play, from this computer's
/// images queue. Starts the app for it if nothing runs (and plays no game then).
#[tauri::command]
async fn images_add(app_handle: AppHandle, app: State<'_, App>, games: Vec<(u64, String)>) -> Result<usize, String> {
    api(&app).await?;
    let n = app.images.add(games);
    start_runner(&app_handle, &app, false).await.map_err(|e| format!("{e:#}"))?;
    Ok(n)
}

/// The header's "Images only": every Ren'Py, RPG Maker, Twine and HTML game not approved yet and short on
/// screenshots, fewest first, that was not on the images list before. (added, waiting)
#[tauri::command]
async fn images_auto(app_handle: AppHandle, app: State<'_, App>) -> Result<(usize, usize), String> {
    let api = api(&app).await?;
    let mut games = Vec::new();
    // Twine games are often listed as html5; a game with no image list costs two requests
    for engine in ["renpy", "rpgm", "twine", "html5"] {
        let mut page = 1u64;
        loop {
            let q = [
                ("engine", engine.to_string()),
                ("max_screenshots", (images::ENOUGH - 1).to_string()),
                ("sort", "screenshots".into()),
                ("dir", "asc".into()),
                ("per_page", "200".into()),
                ("page", page.to_string()),
            ];
            let got = api.games(&q).await.map_err(|e| {
                if e.downcast_ref::<screens_core::api::Preparing>().is_some() { "The server is preparing the games list: try again in a minute.".to_string() } else { e.to_string() }
            })?;
            games.extend(got.data.into_iter().map(|g| (g.id, g.name)));
            if page >= got.meta["last_page"].as_u64().unwrap_or(1) {
                break;
            }
            page += 1;
        }
    }
    let added = app.images.add_new(games);
    let waiting = app.images.list().iter().filter(|i| matches!(i.status, images::Status::Waiting | images::Status::Running)).count();
    if waiting > 0 {
        start_runner(&app_handle, &app, false).await.map_err(|e| format!("{e:#}"))?;
    }
    Ok((added, waiting))
}

#[tauri::command]
async fn images_list(app: State<'_, App>) -> Result<Vec<images::Item>, String> {
    Ok(app.images.list())
}

#[tauri::command]
async fn images_remove(app: State<'_, App>, ids: Vec<u64>) -> Result<(), String> {
    app.images.remove(&ids);
    Ok(())
}

/// The full run of games in the images list, through the server's queue. How many it took
/// (it takes no approved game).
#[tauri::command]
async fn images_full_run(app: State<'_, App>, ids: Vec<u64>) -> Result<u64, String> {
    let api = api(&app).await?;
    let mut queued = 0;
    // the server takes at most 500 a call
    for part in ids.chunks(500) {
        let n = api.queue(part).await.map_err(err)?;
        queued += n;
        if n == part.len() as u64 {
            app.images.set_full_queued(part);
        }
    }
    Ok(queued)
}

#[tauri::command]
async fn screenshots(app: State<'_, App>, id: u64) -> Result<Value, String> {
    api(&app).await?.screenshots(id).await.map_err(err)
}

/// Games skipped because their original is missing game files too.
#[tauri::command]
async fn broken(app: State<'_, App>) -> Result<Value, String> {
    api(&app).await?.broken().await.map_err(err)
}

/// "Play again": clears a game's broken-at-the-source flag.
#[tauri::command]
async fn unbreak(app: State<'_, App>, id: u64) -> Result<(), String> {
    api(&app).await?.unbreak(id).await.map_err(err)
}

#[tauri::command]
async fn ai_usage(app: State<'_, App>) -> Result<Value, String> {
    api(&app).await?.ai_usage().await.map_err(err)
}

/// `play`: games are played (one already running for images only starts playing too);
/// else only the images queue runs, and the runner stops when that is empty.
async fn start_runner(handle: &AppHandle, app: &App, play: bool) -> Result<()> {
    let _one = app.starting.lock().await;
    let running = app.inner.lock().await.runner.clone().filter(|r| !r.stop.load(Ordering::SeqCst));
    if let Some(r) = running {
        if !play || r.play.load(Ordering::SeqCst) {
            return Ok(());
        }
        r.browsers.for_slot(0).await?;
        if app.images.start_play(&r.play, &r.stop) {
            return Ok(());
        }
    }
    let (api, settings) = {
        let inner = app.inner.lock().await;
        (inner.api.clone().ok_or_else(|| anyhow!("not connected"))?, App::settings(&inner.config))
    };
    let h = handle.clone();
    // one update every ~120 ms, not one per downloaded chunk (thousands a second)
    let last = std::sync::Mutex::new(std::time::Instant::now() - std::time::Duration::from_secs(1));
    let exe = chrome::ensure_chrome(&app.dir, move |got, total| {
        let mut l = last.lock().unwrap();
        if got >= total || l.elapsed() >= std::time::Duration::from_millis(120) {
            *l = std::time::Instant::now();
            let _ = h.emit("chrome", json!({ "got": got, "total": total }));
        }
    })
    .await?;
    let browsers = chrome::Browsers::new(exe, app.dir.clone(), !settings.show);
    browsers.set_per_chrome(settings.games_per_chrome.unwrap_or_else(chrome::Browsers::default_per_chrome));
    // the first worker's Chrome now: a launch problem shows on Start, not later
    if play {
        browsers.for_slot(0).await?;
    }
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let runner = Runner::new(api, browsers, settings, tx).with_images(app.images.clone(), play);
    let h = handle.clone();
    let logs = app.dir.join("logs");
    tokio::spawn(async move {
        let _ = std::fs::create_dir_all(&logs);
        while let Some(e) = rx.recv().await {
            // every line also to logs/screens-YYYY-MM-DD.log, to send when something breaks
            let line = match &e {
                worker::Event::Log { slot, line } => Some(format!("w{slot} {line}")),
                worker::Event::Phase { slot, game_id, phase, .. } => Some(format!("w{slot} [phase] {phase} (game {})", game_id.map(|g| g.to_string()).unwrap_or_default())),
                worker::Event::Finished { slot, game_id, kept, uploaded, reason, .. } => Some(format!("w{slot} [finished] game {game_id}: {kept} kept, {uploaded} uploaded ({reason})")),
                _ => None,
            };
            if let Some(line) = line {
                let now = chrono::Local::now();
                let path = logs.join(format!("screens-{}.log", now.format("%Y-%m-%d")));
                if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
                    use std::io::Write;
                    let _ = writeln!(f, "{} {line}", now.format("%H:%M:%S"));
                }
            }
            let _ = h.emit("screens", &e);
        }
    });
    let r = runner.clone();
    let h = handle.clone();
    let task = tokio::spawn(async move {
        r.clone().run().await;
        // not when another runner has started since (this one ended by itself)
        let app = h.state::<App>();
        let current = app.inner.lock().await.runner.clone();
        if current.is_none_or(|c| Arc::ptr_eq(&c, &r)) {
            let _ = h.emit("stopped", json!({}));
        }
    });
    let mut inner = app.inner.lock().await;
    inner.runner = Some(runner);
    inner.run_task = Some(task);
    Ok(())
}

/// A line in today's log file (logs/screens-YYYY-MM-DD.log).
fn file_log(dir: &std::path::Path, line: &str) {
    let now = chrono::Local::now();
    let _ = std::fs::create_dir_all(dir.join("logs"));
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("logs").join(format!("screens-{}.log", now.format("%Y-%m-%d")))) {
        use std::io::Write;
        let _ = writeln!(f, "{} {line}", now.format("%H:%M:%S"));
    }
}

#[tauri::command]
async fn start(handle: AppHandle, app: State<'_, App>) -> Result<(), String> {
    file_log(&app.dir, "[app] start");
    start_runner(&handle, &app, true).await.map_err(|e| {
        let why = format!("{e:#}");
        file_log(&app.dir, &format!("[app] could not start: {why}"));
        why
    })
}

#[tauri::command]
async fn pause(app: State<'_, App>, paused: bool) -> Result<(), String> {
    if let Some(r) = &app.inner.lock().await.runner {
        r.paused.store(paused, Ordering::Relaxed);
    }
    Ok(())
}

/// Stop after the games being played now are finished and uploaded.
#[tauri::command]
async fn stop(app: State<'_, App>) -> Result<(), String> {
    let (runner, task) = {
        let mut inner = app.inner.lock().await;
        (inner.runner.take(), inner.run_task.take())
    };
    if let Some(r) = runner {
        r.stop.store(true, Ordering::Relaxed);
        if let Some(t) = task {
            let _ = t.await;
        }
        r.browsers.shutdown_all().await;
    }
    Ok(())
}

#[tauri::command]
async fn open_logs(handle: AppHandle, app: State<'_, App>) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    let dir = app.dir.join("logs");
    std::fs::create_dir_all(&dir).map_err(err)?;
    handle.opener().open_path(dir.to_string_lossy(), None::<&str>).map_err(err)
}

#[tauri::command]
async fn save_config(app: State<'_, App>, config: Config) -> Result<(), String> {
    let mut inner = app.inner.lock().await;
    let show_changed = inner.config.show != config.show;
    let server = inner.config.server.clone();
    let user = inner.config.user.clone();
    inner.config = Config { server, user, ..config };
    app.save(&inner.config).map_err(err)?;
    if let Some(r) = &inner.runner {
        *r.settings.lock().unwrap() = App::settings(&inner.config);
        // games that start from now on
        r.browsers.set_per_chrome(inner.config.games_per_chrome.unwrap_or_else(chrome::Browsers::default_per_chrome));
        if show_changed {
            r.browsers.place_all(inner.config.show).await;
        }
    }
    Ok(())
}

/// bsfg-screens://connect?server=...&token=... from the admin's Connect app button.
async fn handle_link(handle: &AppHandle, link: &str) {
    let Ok(url) = url::Url::parse(link) else { return };
    if url.host_str() != Some("connect") {
        return;
    }
    let get = |k: &str| url.query_pairs().find(|(n, _)| n == k).map(|(_, v)| v.into_owned());
    let (Some(server), Some(token)) = (get("server"), get("token")) else { return };
    let app = handle.state::<App>();
    let result = do_connect(&app, &server, &token).await;
    let _ = handle.emit("connected", json!({ "ok": result.is_ok(), "error": result.err().map(|e| e.to_string()) }));
    if let Some(w) = handle.get_webview_window("main") {
        let _ = w.set_focus();
    }
}

/// Claude off for the account (no credit, a spend cap, the key refused): the window
/// shows it while it lasts ("account" event), and a notification tells it once each
/// time it starts, as nobody may be watching the window.
fn watch_ai_account(h: tauri::AppHandle) {
    tauri::async_runtime::spawn(async move {
        let mut last: Option<String> = None;
        loop {
            let now = screens_core::ai_client::claude_down();
            if now != last {
                let _ = h.emit("account", json!({ "claude": now }));
                if let (None, Some(reason)) = (&last, &now) {
                    use tauri_plugin_notification::NotificationExt;
                    let _ = h
                        .notification()
                        .builder()
                        .title("bsfg Screens: Claude is off")
                        .body(format!("{reason}. Games still play; galleries are picked by the local models only until it is fixed."))
                        .show();
                }
                last = now;
            }
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        }
    });
}

fn main() {
    tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into())).init();
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, argv, _| {
            // a second launch (Windows / Linux deep link) hands its link to this one
            if let Some(link) = argv.iter().find(|a| a.starts_with("bsfg-screens://")).cloned() {
                let h = app.clone();
                tauri::async_runtime::spawn(async move { handle_link(&h, &link).await });
            }
        }))
        .plugin(tauri_plugin_deep_link::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_notification::init())
        .setup(|app| {
            watch_ai_account(app.handle().clone());
            let dir = app.path().app_data_dir()?;
            let config: Config = std::fs::read(dir.join("config.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
            let api = (!config.server.is_empty()).then(|| token_for(&config.server).and_then(|t| Api::new(&config.server, &t).ok())).flatten();
            let autostart = config.autostart && api.is_some();
            let images = Arc::new(ImageQueue::load(dir.join("images-queue.json")));
            app.manage(App { inner: Mutex::new(Inner { config, api, runner: None, run_task: None }), starting: Mutex::new(()), images, dir });

            let h = app.handle().clone();
            app.deep_link().on_open_url(move |event| {
                for url in event.urls() {
                    let (h, link) = (h.clone(), url.to_string());
                    tauri::async_runtime::spawn(async move { handle_link(&h, &link).await });
                }
            });
            #[cfg(any(windows, target_os = "linux"))]
            {
                let _ = app.deep_link().register_all();
            }
            if autostart {
                let h = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    let app = h.state::<App>();
                    if let Err(e) = start_runner(&h, &app, true).await {
                        let _ = h.emit("screens", json!({ "type": "log", "slot": 0, "line": format!("could not start: {e}") }));
                    }
                });
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![load, connect, disconnect, games, queue, play_now, images_add, images_auto, images_list, images_remove, images_full_run, ai_usage, screenshots, broken, unbreak, start, pause, stop, save_config, open_logs, save_ai_key, remove_ai_key, test_ai_key])
        .build(tauri::generate_context!())
        .expect("error while building the app")
        .run(|handle, event| {
            // quitting ends the app's Chrome too: one left running holds the profile
            // and the next start cannot launch its own
            if let tauri::RunEvent::Exit = event {
                let app = handle.state::<App>();
                let runner = app.inner.blocking_lock().runner.clone();
                if let Some(r) = runner {
                    r.stop.store(true, Ordering::Relaxed);
                    r.browsers.kill_all();
                }
            }
        });
}
