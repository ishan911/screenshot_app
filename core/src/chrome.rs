//! The app's own Chrome: Chrome for Testing at a pinned version, downloaded once
//! into the app's data folder (never the user's own Chrome or profile), launched
//! with the flags that let games run in windows nobody looks at, one window and
//! browser context per worker.

use anyhow::{anyhow, bail, Context, Result};
use chromiumoxide::browser::{Browser, BrowserConfig};
use chromiumoxide::cdp::browser_protocol::browser::BrowserContextId;
use chromiumoxide::cdp::browser_protocol::target::{CreateBrowserContextParams, CreateTargetParams};
use chromiumoxide::Page;
use futures::StreamExt;
use serde_json::{json, Value};
use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::task::JoinHandle;

/// Upgraded on purpose, never by an auto-update mid-run (a new Chrome can change
/// CDP or GPU behaviour). Bench the player after changing it.
pub const CHROME_VERSION: &str = "157.0.8103.78";

/// The emulated game view: screens.py's SCREENS_VIEW finding (1280x720 plays
/// dialogue faster than 1920 under software GL, and is plenty for a gallery).
pub const VIEW_W: u32 = 1280;
pub const VIEW_H: u32 = 720;

fn platform() -> Result<&'static str> {
    Ok(match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => "mac-arm64",
        ("macos", "x86_64") => "mac-x64",
        ("windows", "x86_64") => "win64",
        ("linux", "x86_64") => "linux64",
        (os, arch) => bail!("no Chrome for Testing build for {os}/{arch}"),
    })
}

fn executable_in(dir: &Path, platform: &str) -> PathBuf {
    let root = dir.join(format!("chrome-{platform}"));
    match platform {
        "mac-arm64" | "mac-x64" => root.join("Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing"),
        "win64" => root.join("chrome.exe"),
        _ => root.join("chrome"),
    }
}

/// The pinned Chrome's executable, downloading it first if it is not there yet.
/// `progress` gets (bytes so far, total) while downloading.
pub async fn ensure_chrome(app_dir: &Path, progress: impl Fn(u64, u64)) -> Result<PathBuf> {
    // a Chrome to try without a rebuild (benchmarks)
    if let Ok(exe) = std::env::var("SCREENS_CHROME_EXE") {
        return Ok(PathBuf::from(exe));
    }
    let platform = platform()?;
    let dir = app_dir.join("chrome").join(CHROME_VERSION);
    let exe = executable_in(&dir, platform);
    if exe.exists() {
        return Ok(exe);
    }
    tokio::fs::create_dir_all(&dir).await?;
    let url = format!("https://storage.googleapis.com/chrome-for-testing-public/{CHROME_VERSION}/{platform}/chrome-{platform}.zip");
    tracing::info!("downloading Chrome for Testing {CHROME_VERSION} ({platform})");

    let zip_path = dir.join("chrome.zip");
    let mut res = reqwest::get(&url).await?.error_for_status().with_context(|| format!("download {url}"))?;
    let total = res.content_length().unwrap_or(0);
    let mut file = tokio::fs::File::create(&zip_path).await?;
    let mut got = 0u64;
    while let Some(chunk) = res.chunk().await? {
        tokio::io::AsyncWriteExt::write_all(&mut file, &chunk).await?;
        got += chunk.len() as u64;
        progress(got, total);
    }
    drop(file);

    let (zip, out) = (zip_path.clone(), dir.clone());
    tokio::task::spawn_blocking(move || unzip(&zip, &out)).await??;
    let _ = tokio::fs::remove_file(&zip_path).await;
    if !exe.exists() {
        bail!("Chrome unpacked but {} is missing", exe.display());
    }
    Ok(exe)
}

fn unzip(zip: &Path, out: &Path) -> Result<()> {
    if cfg!(target_os = "macos") {
        // ditto keeps the app bundle's symlinks and permissions, which a plain unzip loses
        let status = std::process::Command::new("/usr/bin/ditto").arg("-xk").arg(zip).arg(out).status()?;
        if !status.success() {
            bail!("ditto failed to unpack Chrome");
        }
        return Ok(());
    }
    let mut archive = zip::ZipArchive::new(std::fs::File::open(zip)?)?;
    archive.extract(out)?;
    Ok(())
}

/// One Chrome: the games of one or more worker slots (see Browsers).
pub struct ChromeHost {
    pub browser: Browser,
    handler: JoinHandle<()>,
    /// open game windows by worker slot (Show games, closing one slot's game)
    open: std::sync::Mutex<std::collections::HashMap<usize, (Page, BrowserContextId)>>,
    /// games whose window was closed in this Chrome (Browsers retires it after SHARED_GAMES)
    played: std::sync::atomic::AtomicU32,
    pub headless: bool,
    /// Chrome's process, to end it when the app quits (whatever state the engine is in)
    pub pid: Option<u32>,
}

/// A worker's game window: its own browser context (cookies, cache, storage).
pub struct Tab {
    pub page: Page,
    pub context: BrowserContextId,
    pub slot: usize,
}

impl ChromeHost {
    /// `headless`: no window at all (no Dock icon), still on the GPU (Metal / D3D11);
    /// measured at the same frame rate and screenshot time as windows. Off: windows,
    /// for watching the games.
    pub async fn launch(exe: &Path, profile_dir: &Path, headless: bool) -> Result<Self> {
        // A Chrome left running on this profile (an earlier session that did not close
        // it) makes a new one hand over to it and exit: launch then fails. End it first.
        release_profile(profile_dir);
        match Self::launch_on(exe, profile_dir, headless).await {
            Ok(h) => Ok(h),
            Err(e) => {
                // still held (or broken): a fresh profile, so the app can always play
                tracing::warn!("Chrome did not start on {}: {e:#}; trying a fresh profile", profile_dir.display());
                let fresh = profile_dir.with_file_name(format!("profile-{}", std::process::id()));
                Self::launch_on(exe, &fresh, headless).await.map_err(|e2| e2.context(format!("first try: {e:#}")))
            }
        }
    }

    async fn launch_on(exe: &Path, profile_dir: &Path, headless: bool) -> Result<Self> {
        std::fs::create_dir_all(profile_dir)?;
        let args = [
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-default-apps",
            "--disable-sync",
            "--disable-component-update",
            "--disable-domain-reliability",
            "--metrics-recording-only",
            "--password-store=basic",
            "--use-mock-keychain",
            // games play in windows nobody looks at: no throttling of any kind
            "--disable-background-timer-throttling",
            "--disable-renderer-backgrounding",
            "--disable-backgrounding-occluded-windows",
            "--disable-ipc-flooding-protection",
            "--disable-hang-monitor",
            "--disable-features=CalculateNativeWinOcclusion,IntensiveWakeUpThrottling,Translate,MediaRouter,OptimizationHints",
            // the GPU, always (a blocklisted laptop GPU still beats SwiftShader)
            "--ignore-gpu-blocklist",
            "--enable-gpu-rasterization",
            "--autoplay-policy=no-user-gesture-required",
            "--mute-audio",
        ];
        let mut args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        if headless {
            args.extend(["--headless=new", "--enable-gpu", "--hide-scrollbars"].map(String::from));
            args.push(if cfg!(windows) { "--use-angle=d3d11" } else if cfg!(target_os = "macos") { "--use-angle=metal" } else { "--use-angle=gl" }.into());
        } else {
            args.extend(["--window-size=660,420", "--window-position=40,60"].map(String::from));
        }
        // SCREENS_CHROME_EXTRA: flags to try without a rebuild (benchmarks)
        if let Ok(extra) = std::env::var("SCREENS_CHROME_EXTRA") {
            args.extend(extra.split_whitespace().map(str::to_string));
        }
        // chromiumoxide puts the "--" in front itself: "--x" would reach Chrome as
        // "----x", which Chrome ignores (every flag here was, headless included)
        let args: Vec<String> = args.iter().map(|a| a.trim_start_matches('-').to_string()).collect();
        let config = BrowserConfig::builder()
            .chrome_executable(exe)
            .with_head()
            .disable_default_args()
            .user_data_dir(profile_dir)
            .args(args)
            .viewport(None)
            .launch_timeout(Duration::from_secs(60))
            .request_timeout(Duration::from_secs(60))
            .build()
            .map_err(|e| anyhow!(e))?;
        let (mut browser, mut handler) = Browser::launch(config).await.context("launch Chrome")?;
        let pid = browser.get_mut_child().and_then(|c| c.as_mut_inner().id());
        let handler = tokio::spawn(async move {
            while let Some(event) = handler.next().await {
                if let Err(e) = event {
                    tracing::debug!("chrome handler: {e}");
                }
            }
        });
        Ok(ChromeHost { browser, handler, open: Default::default(), played: Default::default(), headless, pid })
    }

    /// A fresh window for worker `slot`, off-screen unless `show`.
    pub async fn open_tab(&self, slot: usize, show: bool) -> Result<Tab> {
        let context = self.browser.create_browser_context(CreateBrowserContextParams::default()).await?;
        let (left, top) = place(slot, show);
        let mut params = CreateTargetParams::new("about:blank");
        params.browser_context_id = Some(context.clone());
        if !self.headless {
            params.new_window = Some(true);
            params.left = Some(left);
            params.top = Some(top);
            params.width = Some(if show { 660 } else { 480 });
            params.height = Some(if show { 420 } else { 300 });
        }
        let page = self.browser.new_page(params).await?;
        // The game always sees 1280x720 at 1x, whatever the window: shots stay that
        // size and a small or hidden window costs nothing. The screen too: left out,
        // it reads 800x600, and Ren'Py's web build fits its picture to the screen
        // (1066x600 inside the 1280x720 canvas: a black band over and beside every
        // shot, 30% of the frame, on most Ren'Py galleries until 2026-12-20).
        raw(&page, "Emulation.setDeviceMetricsOverride", json!({
            "width": VIEW_W, "height": VIEW_H, "deviceScaleFactor": 1, "mobile": false,
            "screenWidth": VIEW_W, "screenHeight": VIEW_H,
        }))
        .await?;
        self.open.lock().unwrap().insert(slot, (page.clone(), context.clone()));
        Ok(Tab { page, context, slot })
    }

    /// Every open game window on screen (tiled) or off it.
    pub async fn place_all(&self, show: bool) {
        if self.headless {
            return;
        }
        let pages: Vec<(usize, Page)> = self.open.lock().unwrap().iter().map(|(k, v)| (*k, v.0.clone())).collect();
        for (slot, page) in pages {
            let _ = self.place_page(&page, slot, show).await;
        }
    }

    async fn place_page(&self, page: &Page, slot: usize, show: bool) -> Result<()> {
        let win = raw(page, "Browser.getWindowForTarget", json!({})).await?;
        let (left, top) = place(slot, show);
        raw(page, "Browser.setWindowBounds", json!({
            "windowId": win["windowId"],
            "bounds": { "left": left, "top": top, "width": if show { 660 } else { 480 }, "height": if show { 420 } else { 300 }, "windowState": "normal" },
        }))
        .await?;
        Ok(())
    }

    pub async fn close_tab(&self, tab: Tab) {
        {
            let mut open = self.open.lock().unwrap();
            if open.get(&tab.slot).map(|p| p.0.target_id() == tab.page.target_id()).unwrap_or(false) {
                open.remove(&tab.slot);
            }
        }
        self.played.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let _ = tab.page.close().await;
        let _ = self.browser.dispose_browser_context(tab.context).await;
    }

    /// Close one slot's game window (and its browser context) from outside its run, so
    /// the other games in this Chrome play on: that run's next CDP call fails.
    pub async fn close_slot_tab(&self, slot: usize) {
        let tab = self.open.lock().unwrap().remove(&slot);
        if let Some((page, context)) = tab {
            self.played.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let _ = tokio::time::timeout(Duration::from_secs(10), page.close()).await;
            let _ = tokio::time::timeout(Duration::from_secs(10), self.browser.dispose_browser_context(context)).await;
        }
    }

    /// Chrome answers CDP within 5 s (not hung).
    pub async fn responsive(&self) -> bool {
        self.alive() && matches!(tokio::time::timeout(Duration::from_secs(5), self.browser.version()).await, Ok(Ok(_)))
    }

    pub fn played(&self) -> u32 {
        self.played.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Chrome's process still running.
    pub fn alive(&self) -> bool {
        match self.pid {
            Some(pid) => std::process::Command::new("kill").args(["-0", &pid.to_string()]).status().map(|s| s.success()).unwrap_or(true),
            None => true,
        }
    }

    /// End Chrome now, from anywhere (the app quitting): no await, no engine needed.
    pub fn kill_now(&self) {
        if let Some(pid) = self.pid {
            kill_tree(pid);
        }
    }

    pub async fn shutdown(mut self) {
        let _ = self.browser.close().await;
        let _ = self.browser.wait().await;
        self.handler.abort();
    }
}

/// Window position for a worker: a 2x2 tile when shown, far off to the left when not
/// (off-screen, not minimised: a minimised window stops drawing).
fn place(slot: usize, show: bool) -> (i64, i64) {
    if show {
        (40 + (slot % 2) as i64 * 670, 60 + (slot / 2) as i64 * 430)
    } else {
        (-2400 - slot as i64 * 520, 0)
    }
}

/// Any CDP command by name, for the many the player sends with JSON params.
#[derive(Debug, Clone)]
pub struct Raw {
    pub method: Cow<'static, str>,
    pub params: Value,
}

impl serde::Serialize for Raw {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        self.params.serialize(s)
    }
}

impl chromiumoxide::types::Method for Raw {
    fn identifier(&self) -> chromiumoxide::types::MethodId {
        self.method.clone()
    }
}

impl chromiumoxide::types::Command for Raw {
    type Response = Value;
}

pub async fn raw(page: &Page, method: &'static str, params: Value) -> Result<Value> {
    let res = page
        .execute(Raw { method: Cow::Borrowed(method), params })
        .await
        .with_context(|| format!("CDP {method}"))?;
    Ok(res.result)
}

/// End a Chrome still running on this profile: its SingletonLock names it
/// ("host-pid") on macOS and Linux; Windows has no such link, and the fresh-profile
/// retry in `launch` covers it there.
pub fn release_profile(profile_dir: &Path) {
    #[cfg(unix)]
    {
        let lock = profile_dir.join("SingletonLock");
        if let Ok(target) = std::fs::read_link(&lock) {
            if let Some(pid) = target.to_string_lossy().rsplit('-').next().and_then(|p| p.parse::<u32>().ok()) {
                // only a Chrome on this very profile
                let cmd = std::process::Command::new("ps").args(["-o", "command=", "-p", &pid.to_string()]).output().ok();
                let ours = cmd.map(|o| String::from_utf8_lossy(&o.stdout).contains(&*profile_dir.to_string_lossy())).unwrap_or(false);
                if ours {
                    tracing::info!("ending a Chrome left running on the profile (pid {pid})");
                    kill_tree(pid);
                    for _ in 0..30 {
                        if std::process::Command::new("kill").args(["-0", &pid.to_string()]).status().map(|s| !s.success()).unwrap_or(true) {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
            }
        }
        for f in ["SingletonLock", "SingletonSocket", "SingletonCookie"] {
            let _ = std::fs::remove_file(profile_dir.join(f));
        }
    }
}

fn kill_tree(pid: u32) {
    #[cfg(unix)]
    {
        // Chrome's helpers are its children: TERM the browser, then KILL what is left
        let _ = std::process::Command::new("pkill").args(["-TERM", "-P", &pid.to_string()]).status();
        let _ = std::process::Command::new("kill").args(["-TERM", &pid.to_string()]).status();
        std::thread::sleep(Duration::from_millis(500));
        let _ = std::process::Command::new("pkill").args(["-KILL", "-P", &pid.to_string()]).status();
        let _ = std::process::Command::new("kill").args(["-KILL", &pid.to_string()]).status();
    }
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("taskkill").args(["/PID", &pid.to_string(), "/T", "/F"]).status();
    }
}

/// Games a shared Chrome opens before it takes no new ones (and ends once its games
/// are done). A closed game's renderer was once seen holding 1.3-1.8 GB ten minutes
/// later; re-measured 2026-11-30 (pool_closed_game_memory, Dreamland): closing the
/// window and its context took the Chrome from 1824 MB back to 269 MB within 10 s. The
/// limit stays as a guard against slow growth over a long session.
pub const SHARED_GAMES: u32 = 4;

/// The worker slots' Chromes, `per_chrome` slots to a Chrome (slot / per_chrome).
///
/// 1: one Chrome per slot, a fresh one per game (as before 2026-11-30). Measured on an
/// M3 Pro (bench --per-chrome, 4 games, 3 min): 4 Chromes 7.29 GB; 2 per Chrome 6.20 GB
/// (-15%) with play as good (kept 15/15/15/4, shots 56-603 ms); 4 in one 5.83 GB (-20%)
/// but slower (shots 0.3-0.6 s, Dreamland 64 lines instead of 100). Each Chrome's own
/// parts (GPU process ~270 MB, browser ~85 MB, helpers ~100 MB) are what sharing saves.
///
/// A Chrome lives while some slot uses it (`for_slot` .. `close_slot`) and ends when
/// none does. After SHARED_GAMES games it drains: no new games, ended when its last
/// game closes, and the group's next game starts a fresh Chrome (on the group's other
/// profile, `profile-<g>` / `profile-<g>b`). Ending one slot's game (`kill_slot`)
/// closes only its window when the Chrome is shared and still answers.
pub struct Browsers {
    exe: PathBuf,
    base: PathBuf,
    headless: bool,
    /// read at each game's start: a change (Settings) applies to Chromes started after it
    per_chrome: std::sync::atomic::AtomicUsize,
    hosts: tokio::sync::Mutex<Vec<Host>>,
}

struct Host {
    chrome: std::sync::Arc<ChromeHost>,
    /// slot / per when it was launched: after a games-per-Chrome change, new games
    /// join only Chromes of the new grouping
    group: usize,
    per: usize,
    profile: PathBuf,
    /// slots between for_slot and close_slot on this Chrome
    users: std::collections::HashSet<usize>,
    draining: bool,
}

/// Ends Chromes taken out of the list (outside its lock).
async fn end_hosts(gone: Vec<Host>) {
    for h in gone {
        match std::sync::Arc::try_unwrap(h.chrome) {
            Ok(c) => c.shutdown().await,
            Err(c) => c.kill_now(),
        }
    }
}

impl Browsers {
    /// Games per Chrome when not set: SCREENS_PER_CHROME, else 2 (the measured best).
    pub fn default_per_chrome() -> usize {
        std::env::var("SCREENS_PER_CHROME").ok().and_then(|v| v.parse().ok()).unwrap_or(2)
    }

    pub fn new(exe: PathBuf, base: PathBuf, headless: bool) -> Self {
        let b = Browsers { exe, base, headless, per_chrome: Default::default(), hosts: Default::default() };
        b.set_per_chrome(Self::default_per_chrome());
        b
    }

    pub fn with_per_chrome(self, n: usize) -> Self {
        self.set_per_chrome(n);
        self
    }

    /// Games per Chrome from now on (1..=8); games already playing stay where they are.
    pub fn set_per_chrome(&self, n: usize) {
        self.per_chrome.store(n.clamp(1, 8), std::sync::atomic::Ordering::Relaxed);
    }

    pub fn per_chrome(&self) -> usize {
        self.per_chrome.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn headless(&self) -> bool {
        self.headless
    }

    /// The Chrome for this slot's game, launched now if its group has none (or its
    /// Chrome died, or is draining). The slot uses it until `close_slot`.
    pub async fn for_slot(&self, slot: usize) -> Result<std::sync::Arc<ChromeHost>> {
        let per = self.per_chrome();
        let group = slot / per;
        let mut hosts = self.hosts.lock().await;
        let mut gone = Vec::new();
        // dead Chromes go (their games fail and go back to the queue)
        let mut i = 0;
        while i < hosts.len() {
            if hosts[i].chrome.alive() {
                i += 1;
            } else {
                let h = hosts.remove(i);
                h.chrome.kill_now();
                gone.push(h);
            }
        }
        // already using one (a retry, or closing its window at the end)
        if let Some(h) = hosts.iter().find(|h| h.users.contains(&slot)) {
            return Ok(h.chrome.clone());
        }
        let drained_before = hosts.iter().any(|h| h.group == group && h.per == per && h.draining);
        if let Some(h) = hosts.iter_mut().find(|h| h.group == group && h.per == per && !h.draining) {
            if h.chrome.played() >= SHARED_GAMES && !drained_before && per > 1 {
                h.draining = true;
            } else {
                h.users.insert(slot);
                return Ok(h.chrome.clone());
            }
        }
        // a draining Chrome nobody uses ends now
        let mut i = 0;
        while i < hosts.len() {
            if hosts[i].draining && hosts[i].users.is_empty() {
                gone.push(hosts.remove(i));
            } else {
                i += 1;
            }
        }
        // a profile no running Chrome holds (launch ends any Chrome left on its profile);
        // after a games-per-Chrome change, groups can hold both of theirs
        let taken = |n: &str| hosts.iter().any(|h| h.profile.ends_with(n));
        let name = [format!("profile-{group}"), format!("profile-{group}b")]
            .into_iter()
            .chain((2..).map(|i| format!("profile-{group}-{i}")))
            .find(|n| !taken(n))
            .unwrap_or_default();
        let profile = self.base.join(name);
        let launched = ChromeHost::launch(&self.exe, &profile, self.headless).await;
        let chrome = match launched {
            Ok(c) => std::sync::Arc::new(c),
            Err(e) => {
                drop(hosts);
                end_hosts(gone).await;
                return Err(e);
            }
        };
        hosts.push(Host { chrome: chrome.clone(), group, per, profile, users: [slot].into_iter().collect(), draining: false });
        drop(hosts);
        end_hosts(gone).await;
        Ok(chrome)
    }

    /// The app's data folder (Chrome's profiles live in it; so do the runs' shots).
    pub fn data_dir(&self) -> &std::path::Path {
        &self.base
    }

    /// Every running Chrome: its pid and the slots using it.
    pub async fn shares(&self) -> Vec<(Vec<usize>, u32)> {
        self.hosts.lock().await.iter().filter_map(|h| h.chrome.pid.map(|p| (h.users.iter().copied().collect(), p))).collect()
    }

    /// Every running Chrome's pid.
    pub async fn pids(&self) -> Vec<u32> {
        self.shares().await.into_iter().map(|(_, p)| p).collect()
    }

    /// End this slot's game at once (it errors out and goes back to the queue): its
    /// window when other games share the Chrome and it answers, else the whole Chrome.
    pub async fn kill_slot(&self, slot: usize) {
        let mut hosts = self.hosts.lock().await;
        let Some(i) = hosts.iter().position(|h| h.users.contains(&slot)) else { return };
        if hosts[i].users.len() > 1 && hosts[i].chrome.responsive().await {
            hosts[i].users.remove(&slot);
            let chrome = hosts[i].chrome.clone();
            drop(hosts);
            chrome.close_slot_tab(slot).await;
            return;
        }
        let h = hosts.remove(i);
        h.chrome.kill_now();
    }

    /// This slot is done with its Chrome (after each game, and when the slot goes): a
    /// Chrome no slot uses ends.
    pub async fn close_slot(&self, slot: usize) {
        let mut hosts = self.hosts.lock().await;
        let mut leftover = Vec::new();
        for h in hosts.iter_mut() {
            if h.users.remove(&slot) {
                leftover.push(h.chrome.clone());
            }
        }
        let mut gone = Vec::new();
        let mut i = 0;
        while i < hosts.len() {
            if hosts[i].users.is_empty() {
                gone.push(hosts.remove(i));
            } else {
                i += 1;
            }
        }
        drop(hosts);
        // a window the run left open (an error path) in a Chrome that stays
        for c in leftover {
            c.close_slot_tab(slot).await;
        }
        end_hosts(gone).await;
    }

    pub async fn place_all(&self, show: bool) {
        for h in self.hosts.lock().await.iter() {
            h.chrome.place_all(show).await;
        }
    }

    /// From anywhere (the app quitting): no await.
    pub fn kill_all(&self) {
        if let Ok(hosts) = self.hosts.try_lock() {
            for h in hosts.iter() {
                h.chrome.kill_now();
            }
        }
    }

    pub async fn shutdown_all(&self) {
        let gone: Vec<Host> = self.hosts.lock().await.drain(..).collect();
        end_hosts(gone).await;
    }

    pub async fn count(&self) -> usize {
        self.hosts.lock().await.len()
    }
}

#[cfg(test)]
mod pool_tests {
    use super::*;

    /// Needs a Chrome: SCREENS_CHROME_EXE=... cargo test --release -p screens-core --lib pool -- --ignored
    #[tokio::test]
    #[ignore]
    async fn two_slots_share_one_chrome_and_end_apart() {
        let exe = PathBuf::from(std::env::var("SCREENS_CHROME_EXE").expect("SCREENS_CHROME_EXE"));
        let base = std::env::temp_dir().join(format!("pool-test-{}", std::process::id()));
        let b = Browsers::new(exe, base.clone(), true).with_per_chrome(2);
        let h0 = b.for_slot(0).await.unwrap();
        let h1 = b.for_slot(1).await.unwrap();
        assert_eq!(h0.pid, h1.pid, "slots 0 and 1 share a Chrome");
        let h2 = b.for_slot(2).await.unwrap();
        assert_ne!(h0.pid, h2.pid, "slot 2 is the next group");
        let t0 = h0.open_tab(0, false).await.unwrap();
        let t1 = h1.open_tab(1, false).await.unwrap();
        // ending slot 0's game closes its window only: slot 1 plays on
        b.kill_slot(0).await;
        assert!(t0.page.evaluate("1+1").await.is_err(), "slot 0's window is closed");
        assert_eq!(t1.page.evaluate("1+1").await.unwrap().into_value::<i64>().unwrap(), 2);
        assert!(h1.alive());
        // the last user leaving ends the Chrome
        h1.close_tab(t1).await;
        drop((h0, h1));
        b.close_slot(1).await;
        assert_eq!(b.count().await, 1, "only slot 2's Chrome is left");
        b.close_slot(2).await;
        drop(h2);
        assert_eq!(b.count().await, 0);
        let _ = std::fs::remove_dir_all(base);
    }

    /// A games-per-Chrome change while games play: new games take the new grouping, and a
    /// group whose profile a running Chrome holds takes another (launch ends any Chrome
    /// left on its profile, so reusing it would end the games in it).
    #[tokio::test]
    #[ignore]
    async fn pool_change_per_chrome_live() {
        let exe = PathBuf::from(std::env::var("SCREENS_CHROME_EXE").expect("SCREENS_CHROME_EXE"));
        let base = std::env::temp_dir().join(format!("pool-live-{}", std::process::id()));
        let b = Browsers::new(exe, base.clone(), true).with_per_chrome(2);
        let g1 = b.for_slot(2).await.unwrap(); // group 1: profile-1
        b.set_per_chrome(1);
        let s1 = b.for_slot(1).await.unwrap(); // now group 1 too, but profile-1 is held
        assert_ne!(g1.pid, s1.pid);
        assert!(g1.alive(), "the running Chrome was not ended by the new launch");
        assert_eq!(b.count().await, 2);
        drop((g1, s1));
        b.shutdown_all().await;
        let _ = std::fs::remove_dir_all(base);
    }

    /// SCREENS_LEAK_URL=<game> ... pool -- --ignored --nocapture: the Chrome's footprint by
    /// process kind with the game open 60 s, then 10 s and 60 s after its window closed.
    #[tokio::test]
    #[ignore]
    async fn pool_closed_game_memory() {
        let Ok(url) = std::env::var("SCREENS_LEAK_URL") else { return };
        let exe = PathBuf::from(std::env::var("SCREENS_CHROME_EXE").expect("SCREENS_CHROME_EXE"));
        let base = std::env::temp_dir().join(format!("pool-leak-{}", std::process::id()));
        let b = Browsers::new(exe, base.clone(), true).with_per_chrome(2);
        let h = b.for_slot(0).await.unwrap();
        let pid = h.pid.unwrap();
        let show = |when: &str| {
            let k = crate::memory::by_kind(&[pid]);
            let line: Vec<String> = k.iter().map(|(n, (b, c))| format!("{n} x{c} {} MB", b >> 20)).collect();
            println!("LEAK {when}: total {} MB | {}", k.values().map(|v| v.0).sum::<u64>() >> 20, line.join(", "));
        };
        show("empty");
        let t = h.open_tab(0, false).await.unwrap();
        raw(&t.page, "Page.navigate", json!({ "url": url })).await.unwrap();
        tokio::time::sleep(Duration::from_secs(60)).await;
        show("game open 60 s");
        h.close_tab(t).await;
        tokio::time::sleep(Duration::from_secs(10)).await;
        show("closed 10 s");
        tokio::time::sleep(Duration::from_secs(50)).await;
        show("closed 60 s");
        drop(h);
        b.shutdown_all().await;
        let _ = std::fs::remove_dir_all(base);
    }

    /// SCREENS_LEAK_URL=<canvas game> ... pool_peek -- --ignored --nocapture: in-page
    /// change check vs screenshot on the same frame (difference, time).
    #[tokio::test]
    #[ignore]
    async fn pool_peek_parity() {
        let Ok(url) = std::env::var("SCREENS_LEAK_URL") else { return };
        let exe = PathBuf::from(std::env::var("SCREENS_CHROME_EXE").expect("SCREENS_CHROME_EXE"));
        let base = std::env::temp_dir().join(format!("pool-peek-{}", std::process::id()));
        let b = Browsers::new(exe, base.clone(), true);
        let h = b.for_slot(0).await.unwrap();
        let t = h.open_tab(0, false).await.unwrap();
        for src in crate::js::init_scripts() {
            raw(&t.page, "Page.addScriptToEvaluateOnNewDocument", json!({ "source": src })).await.unwrap();
        }
        raw(&t.page, "Page.navigate", json!({ "url": url })).await.unwrap();
        tokio::time::sleep(Duration::from_secs(40)).await;
        let gt = crate::tab::GameTab::new(t.page.clone());
        for i in 0..3 {
            let t0 = std::time::Instant::now();
            let p = gt.sharp().await.unwrap();
            let tp = t0.elapsed().as_millis();
            let t0 = std::time::Instant::now();
            let g = gt.grab(Some(320.0), 50, None).await.unwrap();
            let tg = t0.elapsed().as_millis();
            let g = crate::shots::grey(&g.image, 160, 90);
            let moved = p.iter().zip(&g).filter(|(a, b)| (**a - **b).abs() > 20.0).count() as f32 / p.len() as f32;
            println!("PEEK {i}: peeks {} | peek {tp} ms, grab {tg} ms | mean diff {:.2}, share moved >20: {:.3}", gt.peek_count(), crate::shots::mean_diff(&p, &g), moved);
        }
        for i in 0..15 {
            let v = gt.eval(&format!("({})(64, 36)", crate::tab::PEEK_JS), true).await;
            let r = v.as_ref().and_then(|v| v.as_str()).map(|s| if s.len() > 16 { "image" } else { s }).unwrap_or("none").to_string();
            let fr = gt.eval("window.__shotTicks ? window.__shotTicks() : -1", false).await;
            println!("PEEKRAW {i}: {r} ticks {fr:?}");
            if i == 5 { gt.press(&crate::tab::SPACE).await; }
            tokio::time::sleep(Duration::from_millis(700)).await;
        }
        h.close_tab(t).await;
        drop(h);
        b.shutdown_all().await;
        let _ = std::fs::remove_dir_all(base);
    }
}