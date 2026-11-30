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

/// One Chrome for all of the app's workers.
pub struct ChromeHost {
    pub browser: Browser,
    handler: JoinHandle<()>,
    /// open game windows by worker slot, for Show games
    open: std::sync::Mutex<std::collections::HashMap<usize, Page>>,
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
        Ok(ChromeHost { browser, handler, open: Default::default(), headless, pid })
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
        // size and a small or hidden window costs nothing.
        raw(&page, "Emulation.setDeviceMetricsOverride", json!({
            "width": VIEW_W, "height": VIEW_H, "deviceScaleFactor": 1, "mobile": false,
        }))
        .await?;
        self.open.lock().unwrap().insert(slot, page.clone());
        Ok(Tab { page, context, slot })
    }

    /// Every open game window on screen (tiled) or off it.
    pub async fn place_all(&self, show: bool) {
        if self.headless {
            return;
        }
        let pages: Vec<(usize, Page)> = self.open.lock().unwrap().iter().map(|(k, v)| (*k, v.clone())).collect();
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
            if open.get(&tab.slot).map(|p| p.target_id() == tab.page.target_id()).unwrap_or(false) {
                open.remove(&tab.slot);
            }
        }
        let _ = tab.page.close().await;
        let _ = self.browser.dispose_browser_context(tab.context).await;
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

/// One Chrome per worker. Measured on an M3 Pro: four games in one Chrome shared its
/// GPU process and screenshot path (screenshots 0.6–2 s, a third to half fewer dialogue
/// lines); four games in four Chromes played as well as one alone. Each slot has its
/// own profile (`profile-<slot>`), launched when the slot first plays and closed when
/// the slot goes away.
pub struct Browsers {
    exe: PathBuf,
    base: PathBuf,
    headless: bool,
    hosts: tokio::sync::Mutex<std::collections::HashMap<usize, std::sync::Arc<ChromeHost>>>,
}

impl Browsers {
    pub fn new(exe: PathBuf, base: PathBuf, headless: bool) -> Self {
        Browsers { exe, base, headless, hosts: Default::default() }
    }

    pub fn headless(&self) -> bool {
        self.headless
    }

    /// This slot's Chrome, launched now if it has none (or its Chrome died).
    pub async fn for_slot(&self, slot: usize) -> Result<std::sync::Arc<ChromeHost>> {
        let mut hosts = self.hosts.lock().await;
        if let Some(h) = hosts.get(&slot) {
            if h.alive() {
                return Ok(h.clone());
            }
            h.kill_now();
            hosts.remove(&slot);
        }
        let host = std::sync::Arc::new(ChromeHost::launch(&self.exe, &self.base.join(format!("profile-{slot}")), self.headless).await?);
        hosts.insert(slot, host.clone());
        Ok(host)
    }

    /// The app's data folder (Chrome's profiles live in it; so do the runs' shots).
    pub fn data_dir(&self) -> &std::path::Path {
        &self.base
    }

    /// (slot, Chrome's pid) of every running worker Chrome.
    pub async fn pids(&self) -> Vec<(usize, u32)> {
        self.hosts.lock().await.iter().filter_map(|(slot, h)| h.pid.map(|p| (*slot, p))).collect()
    }

    /// End a slot's Chrome at once (its game errors out and goes back to the queue).
    pub async fn kill_slot(&self, slot: usize) {
        if let Some(h) = self.hosts.lock().await.remove(&slot) {
            h.kill_now();
        }
    }

    pub async fn close_slot(&self, slot: usize) {
        if let Some(h) = self.hosts.lock().await.remove(&slot) {
            match std::sync::Arc::try_unwrap(h) {
                Ok(h) => h.shutdown().await,
                Err(h) => h.kill_now(),
            }
        }
    }

    pub async fn place_all(&self, show: bool) {
        for h in self.hosts.lock().await.values() {
            h.place_all(show).await;
        }
    }

    /// From anywhere (the app quitting): no await.
    pub fn kill_all(&self) {
        if let Ok(hosts) = self.hosts.try_lock() {
            for h in hosts.values() {
                h.kill_now();
            }
        }
    }

    pub async fn shutdown_all(&self) {
        let slots: Vec<usize> = self.hosts.lock().await.keys().copied().collect();
        for s in slots {
            self.close_slot(s).await;
        }
    }

    pub async fn count(&self) -> usize {
        self.hosts.lock().await.len()
    }
}
