//! screens-app CLI: the engine without the window (the Tauri app runs the same code).

use anyhow::Result;
use clap::{Parser, Subcommand};
use screens_core::{api::Api, chrome, js, tab::GameTab, worker};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use serde_json::json;
use std::path::PathBuf;
use std::time::Duration;

#[derive(Parser)]
#[command(name = "screens-app", version)]
struct Cli {
    /// The app's data folder (Chrome, profile, logs)
    #[arg(long, global = true)]
    data: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Play the queue until stopped (Ctrl-C): claim, play, repair, upload, next.
    Run {
        #[command(flatten)]
        play: PlayArgs,
    },
    /// Play these games once each (not through the queue), then stop.
    Play {
        game_ids: Vec<u64>,
        #[command(flatten)]
        play: PlayArgs,
    },
    /// A Ren'Py web build's own art (art.rs), chosen as the app does (local models +
    /// Claude through SCREENS_SERVER / SCREENS_TOKEN): the fetched pictures to
    /// out/candidates, the picks to out/picked. Nothing uploaded.
    Art {
        url: String,
        #[arg(long)]
        out: PathBuf,
        #[arg(long, default_value_t = 15)]
        keep: u32,
        #[arg(long)]
        models: Option<PathBuf>,
    },
    /// Play one game URL with no server (no repair, no upload): kept shots to --out.
    Try {
        url: String,
        #[arg(long)]
        engine: Option<String>,
        #[arg(long, default_value_t = 3)]
        minutes: u64,
        #[arg(long, default_value_t = 15)]
        keep: u32,
        #[arg(long)]
        out: PathBuf,
        #[arg(long)]
        show: bool,
        /// also write every distinct frame (all/NNN.jpg), for building the evaluation set
        #[arg(long)]
        all: bool,
        /// usable-frame budget (the app uses 40)
        #[arg(long, default_value_t = 40)]
        frames: u32,
        /// choose the gallery as the app does (local models + Claude through the server's
        /// proxy: SCREENS_SERVER / SCREENS_TOKEN); picks to out/picked, nothing uploaded
        #[arg(long)]
        curate: bool,
        /// with --curate: collect this many distinct candidates (the app: 120)
        #[arg(long, default_value_t = 120)]
        pool: u32,
        #[arg(long)]
        models: Option<PathBuf>,
        /// play in segments as the app does (the opening, then 3 later parts)
        #[arg(long)]
        segments: bool,
    },
    /// Play URL:ENGINE pairs at once in one Chrome (as the app's workers do), no server:
    /// per game kept shots, frame rate, screenshot time; Chrome's memory.
    Bench {
        games: Vec<String>,
        #[arg(long, default_value_t = 3)]
        minutes: u64,
        /// games per Chrome: 1 = one Chrome per game (as the app's workers), N = the
        /// games share Chromes N at a time, each in its own browser context
        #[arg(long, default_value_t = 1)]
        per_chrome: usize,
    },
    /// Measure the local vision pass on the owner-reviewed evaluation set (bench/eval:
    /// labels.json, crops.json, identities.json, pair_answers.json, claude_groups.json).
    Eval {
        #[arg(long, default_value = "bench/eval")]
        set: PathBuf,
        /// the models folder (default: download into the data folder)
        #[arg(long)]
        models: Option<PathBuf>,
        /// write the numbers here (bench/eval-baseline.json is the committed one)
        #[arg(long)]
        save_baseline: Option<PathBuf>,
        /// compare with these numbers and fail when one got worse by more than 3 points
        #[arg(long)]
        baseline: Option<PathBuf>,
    },
    /// Measure Claude Haiku's rating (curate::rate) against the reviewed labels, through the
    /// server's Claude proxy (paid: ~3 cents for the set).
    RateEval {
        #[arg(long, default_value = "bench/eval")]
        set: PathBuf,
        #[arg(long, env = "SCREENS_SERVER")]
        server: String,
        #[arg(long, env = "SCREENS_TOKEN", hide_env_values = true)]
        token: String,
    },
    /// Open URLs in N off-screen windows and report each one's frame rate and screenshot time.
    Smoke {
        urls: Vec<String>,
        #[arg(long, default_value_t = 20)]
        seconds: u64,
        #[arg(long)]
        show: bool,
    },
}

#[derive(clap::Args, Clone)]
struct PlayArgs {
    /// bsfg site (SCREENS_SERVER)
    #[arg(long, env = "SCREENS_SERVER")]
    server: String,
    /// the admin's screens token (SCREENS_TOKEN)
    #[arg(long, env = "SCREENS_TOKEN", hide_env_values = true)]
    token: String,
    #[arg(long, default_value_t = 5)]
    minutes: u64,
    #[arg(long, default_value_t = 15)]
    keep: u32,
    /// fixed worker count (default: automatic)
    #[arg(long)]
    workers: Option<usize>,
    /// show the game windows
    #[arg(long)]
    show: bool,
}

async fn start(dir: &PathBuf, p: &PlayArgs, workers: Option<usize>) -> Result<(Arc<worker::Runner>, tokio::sync::mpsc::UnboundedReceiver<worker::Event>)> {
    let api = Api::new(&p.server, &p.token)?;
    let me = api.me().await?;
    eprintln!("connected to {} as {}", p.server, me["user"]["name"].as_str().unwrap_or("?"));
    let exe = chrome::ensure_chrome(dir, |_, _| {}).await?;
    let browsers = chrome::Browsers::new(exe, dir.clone(), !p.show);
    // the first worker's Chrome now: a launch problem shows at once
    browsers.for_slot(0).await?;
    let settings = worker::Settings { minutes: p.minutes, keep: p.keep, workers, show: p.show, ..Default::default() };
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    Ok((worker::Runner::new(api, browsers, settings, tx), rx))
}

fn print_events(mut rx: tokio::sync::mpsc::UnboundedReceiver<worker::Event>, until_done: Option<usize>, runner: Arc<worker::Runner>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut finished = 0;
        while let Some(e) = rx.recv().await {
            match &e {
                worker::Event::Log { slot, line } => println!("[w{slot}] {line}"),
                worker::Event::Finished { .. } => {
                    println!("{}", serde_json::to_string(&e).unwrap_or_default());
                    finished += 1;
                    if Some(finished) == until_done {
                        runner.stop.store(true, Ordering::Relaxed);
                    }
                }
                worker::Event::Idle { .. } if until_done.is_some() => runner.stop.store(true, Ordering::Relaxed),
                _ => {}
            }
        }
    })
}

fn data_dir(cli: &Cli) -> PathBuf {
    cli.data.clone().unwrap_or_else(|| dirs::data_dir().unwrap_or_else(std::env::temp_dir).join("bsfg-screens"))
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::from_default_env()).init();
    let cli = Cli::parse();
    let dir = data_dir(&cli);
    match &cli.cmd {
        Cmd::Art { url, out, keep, models } => {
            std::fs::create_dir_all(out)?;
            let log: screens_core::Log = Arc::new(|l: String| println!("{l}"));
            let models = match models { Some(m) => m.clone(), None => screens_core::vision::ensure_models(&dir, |_, _| {}).await? };
            let vision = Arc::new(tokio::task::spawn_blocking(move || screens_core::vision::Vision::load(&models)).await??);
            let mut strip = screens_core::player::strip::Strip::new("renpy");
            strip.keep_on_disk(out.join("candidates"));
            strip.background = Some(Arc::new(screens_core::player::strip::Background::start(vision.clone())));
            let t0 = std::time::Instant::now();
            let Some(got) = screens_core::art::gather(url, &mut strip, &log).await? else {
                println!("RESULT no image list");
                return Ok(());
            };
            println!("[art] {got} distinct in {}s", t0.elapsed().as_secs());
            let server = std::env::var("SCREENS_SERVER").unwrap_or_else(|_| "https://dev.bestfreesexgames.com".into());
            let token = std::env::var("SCREENS_TOKEN").map_err(|_| anyhow::anyhow!("art needs SCREENS_TOKEN"))?;
            let ai = screens_core::ai_client::AiClient::new(Api::new(&server, &token)?, Default::default());
            let settings = worker::Settings { keep: *keep, ..Default::default() };
            let game = screens_core::api::Game {
                id: 0, name: String::new(), slug: String::new(), play_url: Some(url.clone()), engine: Some("renpy".into()),
                mirrored: false, repairable: false, repair_note: None, edit_url: None, screenshots: 0, captured: 0, not_playable: None,
                approved: false,
            };
            let (picked, note) = worker::choose_gallery(&strip, &vision, &ai, &settings, None, &game, &log).await;
            let dir = out.join("picked");
            std::fs::create_dir_all(&dir)?;
            for (i, (jpeg, alt)) in picked.iter().enumerate() {
                let name: String = alt.clone().unwrap_or_default().to_lowercase().chars().map(|c| if c.is_alphanumeric() { c } else { '-' }).take(60).collect();
                std::fs::write(dir.join(format!("{:02}-{name}.jpg", i + 1)), jpeg)?;
            }
            let mut note = note;
            if let Some(o) = note.as_object_mut() {
                o.remove("records");
            }
            println!("RESULT {} picked of {got} in {}s: {}", picked.len(), t0.elapsed().as_secs(), serde_json::to_string(&note)?.chars().take(600).collect::<String>());
        }
        Cmd::Try { url, engine, minutes, keep, out, show, all, frames, curate, pool, models, segments } => {
            std::fs::create_dir_all(out)?;
            let exe = chrome::ensure_chrome(&dir, |_, _| {}).await?;
            let profile = dir.join(format!("profile-try-{}", std::process::id()));
            let host = chrome::ChromeHost::launch(&exe, &profile, !*show).await?;
            let tab = host.open_tab(0, *show).await?;
            let log: screens_core::Log = Arc::new(|l: String| println!("{l}"));
            let api = Api::new("http://localhost", "none")?;
            let monitor = screens_core::monitor::Monitor::attach(&tab.page, api, 0, None, false, log.clone()).await?;
            for src in js::init_scripts() {
                chrome::raw(&tab.page, "Page.addScriptToEvaluateOnNewDocument", json!({ "source": src })).await?;
            }
            chrome::raw(&tab.page, "Emulation.setFocusEmulationEnabled", json!({ "enabled": true })).await?;
            chrome::raw(&tab.page, "Page.navigate", json!({ "url": url })).await?;
            let game = screens_core::api::Game {
                id: 0, name: String::new(), slug: String::new(), play_url: Some(url.clone()), engine: engine.clone(),
                mirrored: false, repairable: false, repair_note: None, edit_url: None, screenshots: 0, captured: 0, not_playable: None,
                approved: false,
            };
            let gt = GameTab::new(tab.page.clone());
            if let Some(why) = screens_core::health::check(&gt, &monitor, url).await {
                println!("RESULT broken_load: {why}");
                host.close_tab(tab).await;
                host.shutdown().await;
                let _ = std::fs::remove_dir_all(&profile);
                return Ok(());
            }
            let mut session = screens_core::player::Session::new(gt, game.clone(), log.clone(), Arc::new(|_| {}), Arc::default());
            session.segments = *segments;
            let mut vision = None;
            if *curate {
                session.pool = Some(*pool);
                session.strip.keep_on_disk(out.join("candidates"));
                // as the app: the local models analyse each shot while the game plays
                let models = match models { Some(m) => m.clone(), None => screens_core::vision::ensure_models(&dir, |_, _| {}).await? };
                let v = Arc::new(tokio::task::spawn_blocking(move || screens_core::vision::Vision::load(&models)).await??);
                session.strip.background = Some(Arc::new(screens_core::player::strip::Background::start(v.clone())));
                vision = Some(v);
            }
            let outcome = session.run(minutes * 60, *keep, if *curate { pool * 2 } else { *frames }).await;
            if let Some(vision) = vision {
                let server = std::env::var("SCREENS_SERVER").unwrap_or_else(|_| "https://dev.bestfreesexgames.com".into());
                let token = std::env::var("SCREENS_TOKEN").map_err(|_| anyhow::anyhow!("--curate needs SCREENS_TOKEN"))?;
                let ai = screens_core::ai_client::AiClient::new(Api::new(&server, &token)?, Default::default());
                let settings = worker::Settings { keep: *keep, ..Default::default() };
                let (mut picked, note) = worker::choose_gallery(&session.strip, &vision, &ai, &settings, None, &game, &log).await;
                screens_core::border::crop_picks(&session.strip, &mut picked, &log);
                let dir = out.join("picked");
                std::fs::create_dir_all(&dir)?;
                for (i, (jpeg, alt)) in picked.iter().enumerate() {
                    let name: String = alt.clone().unwrap_or_default().to_lowercase().chars().map(|c| if c.is_alphanumeric() { c } else { '-' }).collect();
                    std::fs::write(dir.join(format!("{:02}-{name}.jpg", i + 1)), jpeg)?;
                }
                println!("CHOSEN {}", serde_json::to_string(&note)?);
            }
            if *all {
                let dir = out.join("all");
                std::fs::create_dir_all(&dir)?;
                let mut index = Vec::new();
                for (i, k) in session.strip.shots.iter().enumerate() {
                    std::fs::write(dir.join(format!("{:03}.jpg", i + 1)), k.full()?)?;
                    index.push(json!({ "file": format!("{:03}.jpg", i + 1), "clean": k.clean, "place": k.place, "people": k.people, "cg": k.cg, "t": k.t, "score": k.frame.score }));
                }
                std::fs::write(dir.join("index.json"), serde_json::to_string_pretty(&index)?)?;
            }
            let picked = session.strip.pick_best(*keep as usize);
            // as the upload: the game's own frame cut off
            let mut files: Vec<(Vec<u8>, Option<String>)> = picked.iter().map(|k| k.full().map(|j| (j, None))).collect::<std::io::Result<_>>()?;
            screens_core::border::crop_picks(&session.strip, &mut files, &log);
            for (i, (k, (jpeg, _))) in picked.iter().zip(&files).enumerate() {
                std::fs::write(out.join(format!("{:02}-s{:.0}.jpg", i + 1, k.frame.score)), jpeg)?;
            }
            println!("RESULT {} kept {} of {} distinct; errors {}", serde_json::to_string(&outcome)?, picked.len(), session.strip.shots.len(), monitor.errors().len());
            // the commonest errors, for a run that went wrong
            let mut seen: std::collections::BTreeMap<String, usize> = Default::default();
            for e in monitor.errors() {
                let what = format!("{} {} {}", e.kind, e.status.map(|s| s.to_string()).unwrap_or_default(), e.url.clone().or(e.text.clone()).unwrap_or_default());
                *seen.entry(what.chars().take(160).collect()).or_default() += 1;
            }
            let mut top: Vec<_> = seen.into_iter().collect();
            top.sort_by(|a, b| b.1.cmp(&a.1));
            for (what, n) in top.iter().take(8) {
                println!("ERROR x{n} {what}");
            }
            // and the first ones in order, past the interpreter's exit chatter
            for e in monitor.errors().iter().filter(|e| !e.text.as_deref().unwrap_or("").contains("\"# ")).take(25) {
                println!("FIRST {} {} {}", e.kind, e.status.map(|s| s.to_string()).unwrap_or_default(), e.url.clone().or(e.text.clone()).unwrap_or_default().chars().take(200).collect::<String>());
            }
            host.close_tab(tab).await;
            host.shutdown().await;
            let _ = std::fs::remove_dir_all(&profile);
        }
        Cmd::Bench { games, minutes, per_chrome } => {
            let per_chrome = (*per_chrome).max(1);
            let exe = chrome::ensure_chrome(&dir, |_, _| {}).await?;
            let profile = dir.join(format!("profile-bench-{}", std::process::id()));
            // as the app's workers: one Chrome per game (Browsers), or per_chrome games per Chrome
            let browsers = Arc::new(chrome::Browsers::new(exe.clone(), profile.clone(), true).with_per_chrome(per_chrome));
            // Chrome's memory: physical footprint of every Chrome process by kind, every
            // 10 s; the sample with the highest total is kept
            type Kinds = std::collections::BTreeMap<String, (u64, usize)>;
            let peak = Arc::new(std::sync::Mutex::new((0u64, Kinds::new())));
            let (p2, stop_mem) = (peak.clone(), Arc::new(std::sync::atomic::AtomicBool::new(false)));
            let (s2, b2) = (stop_mem.clone(), browsers.clone());
            let mem = tokio::spawn(async move {
                while !s2.load(Ordering::Relaxed) {
                    let roots: Vec<u32> = b2.pids().await;
                    let kinds = tokio::task::spawn_blocking(move || screens_core::memory::by_kind(&roots)).await.unwrap_or_default();
                    let total: u64 = kinds.values().map(|(b, _)| *b).sum();
                    {
                        let mut p = p2.lock().unwrap();
                        if total > p.0 {
                            *p = (total, kinds);
                        }
                    }
                    tokio::time::sleep(Duration::from_secs(10)).await;
                }
            });
            let t0 = std::time::Instant::now();
            let mut tasks = Vec::new();
            for (slot, g) in games.iter().enumerate() {
                let (url, engine) = g.rsplit_once(':').filter(|(_, e)| !e.contains('/')).map(|(u, e)| (u.to_string(), Some(e.to_string()))).unwrap_or((g.clone(), None));
                let browsers = browsers.clone();
                let minutes = *minutes;
                tasks.push(tokio::spawn(async move {
                    let host = browsers.for_slot(slot).await?;
                    let tab = host.open_tab(slot, false).await?;
                    for src in js::init_scripts() {
                        chrome::raw(&tab.page, "Page.addScriptToEvaluateOnNewDocument", json!({ "source": src })).await?;
                    }
                    chrome::raw(&tab.page, "Emulation.setFocusEmulationEnabled", json!({ "enabled": true })).await?;
                    chrome::raw(&tab.page, "Page.navigate", json!({ "url": url })).await?;
                    let game = screens_core::api::Game {
                        id: slot as u64, name: url.clone(), slug: String::new(), play_url: Some(url.clone()), engine,
                        mirrored: false, repairable: false, repair_note: None, edit_url: None, screenshots: 0, captured: 0, not_playable: None,
                approved: false,
                    };
                    let gt = GameTab::new(tab.page.clone());
                    // frame rate: LIVENESS ticks (or rAF in 1 s when the engine hides them), every 20 s
                    let probe_tab = gt.clone();
                    let fps = Arc::new(std::sync::Mutex::new(Vec::<f64>::new()));
                    let f2 = fps.clone();
                    // memory experiment: SCREENS_PRESSURE_SECS=N sends Chrome a critical memory
                    // pressure signal every N s (it drops caches: decoded images, GPU resources)
                    let pressure = std::env::var("SCREENS_PRESSURE_SECS").ok().and_then(|v| v.parse::<u64>().ok());
                    let pressure_tab = gt.clone();
                    let presser = pressure.map(|secs| tokio::spawn(async move {
                        loop {
                            tokio::time::sleep(Duration::from_secs(secs)).await;
                            let _ = pressure_tab.cdp("Memory.simulatePressureNotification", json!({ "level": "critical" })).await;
                        }
                    }));
                    let sampler = tokio::spawn(async move {
                        loop {
                            tokio::time::sleep(Duration::from_secs(20)).await;
                            let v = probe_tab.eval("new Promise(r => { let n = 0; const t0 = performance.now(); const f = () => { n++; if (performance.now() - t0 < 1000) requestAnimationFrame(f); else r(n); }; requestAnimationFrame(f); setTimeout(() => r(n), 2500); })", true).await;
                            if let Some(n) = v.and_then(|v| v.as_f64()) {
                                f2.lock().unwrap().push(n);
                            }
                        }
                    });
                    let log: screens_core::Log = Arc::new(|l: String| if l.contains("[memory]") { eprintln!("{l}") });
                    let mut session = screens_core::player::Session::new(gt.clone(), game, log, Arc::new(|_| {}), Arc::default());
                    let outcome = session.run(minutes * 60, 15, 40).await;
                    sampler.abort();
                    if let Some(p) = presser {
                        p.abort();
                    }
                    let kept = session.strip.pick_best(15).len();
                    let f = fps.lock().unwrap().clone();
                    let (min, avg) = (f.iter().cloned().fold(f64::MAX, f64::min), f.iter().sum::<f64>() / f.len().max(1) as f64);
                    host.close_tab(tab).await;
                    anyhow::Ok(format!(
                        "{:<34} kept {:>2}  lines {:>3}  fps avg {:>5.1} min {:>5.1}  shot {:>4} ms  peeks {:>4}  {}",
                        url.rsplit('/').nth(1).unwrap_or(&url), kept, outcome.lines, avg, if f.is_empty() { 0.0 } else { min }, gt.grab_mean_ms(), gt.peek_count(), outcome.outcome
                    ))
                }));
            }
            let mut lines = Vec::new();
            for t in tasks {
                lines.push(match t.await { Ok(Ok(l)) => l, Ok(Err(e)) => format!("error: {e:#}"), Err(e) => format!("panic: {e}") });
            }
            stop_mem.store(true, Ordering::Relaxed);
            mem.abort();
            let (total, kinds) = peak.lock().unwrap().clone();
            println!(
                "== {} games at once, {} per Chrome ({} Chromes), {}s, Chrome footprint peak {} MB ({} MB per game)",
                games.len(), per_chrome, games.len().div_ceil(per_chrome), t0.elapsed().as_secs(), total >> 20, (total / games.len().max(1) as u64) >> 20
            );
            for (kind, (bytes, n)) in &kinds {
                println!("   {:<14} {:>2} processes {:>6} MB", kind, n, bytes >> 20);
            }
            for l in lines {
                println!("{l}");
            }
            browsers.shutdown_all().await;
            let _ = std::fs::remove_dir_all(&profile);
        }
        Cmd::Run { play } => {
            let (runner, rx) = start(&dir, play, play.workers).await?;
            let printer = print_events(rx, None, runner.clone());
            let r = runner.clone();
            tokio::spawn(async move {
                let _ = tokio::signal::ctrl_c().await;
                eprintln!("stopping after the current games...");
                r.stop.store(true, Ordering::Relaxed);
            });
            runner.clone().run().await;
            printer.abort();
        }
        Cmd::Play { game_ids, play } => {
            let n = game_ids.len();
            let (runner, rx) = start(&dir, play, Some(play.workers.unwrap_or(n.min(4)))).await?;
            runner.local.lock().unwrap().extend(game_ids.iter().rev());
            let printer = print_events(rx, Some(n), runner.clone());
            runner.clone().run().await;
            printer.abort();
        }
        Cmd::Eval { set, models, save_baseline, baseline } => {
            let models = match models {
                Some(m) => m.clone(),
                None => screens_core::vision::ensure_models(&dir, |d, t| if d == t { eprintln!("models ready") }).await?,
            };
            let set = set.clone();
            let metrics = tokio::task::spawn_blocking(move || eval(&set, &models)).await??;
            if let Some(p) = save_baseline {
                std::fs::write(p, serde_json::to_string_pretty(&metrics)?)?;
                println!("baseline saved: {}", p.display());
            }
            if let Some(p) = baseline {
                let old: std::collections::BTreeMap<String, Metric> = serde_json::from_str(&std::fs::read_to_string(p)?)?;
                let worse = gate(&old, &metrics);
                for w in &worse {
                    println!("WORSE {w}");
                }
                if !worse.is_empty() {
                    anyhow::bail!("{} numbers got worse than the baseline by more than {GATE_POINTS} points", worse.len());
                }
                println!("no number worse than the baseline by more than {GATE_POINTS} points");
            }
        }
        Cmd::RateEval { set, server, token } => {
            let api = Api::new(server, token)?;
            let ai = screens_core::ai_client::AiClient::new(api, Default::default());
            let labels: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(set.join("labels.json"))?)?;
            let items: Vec<(&String, &serde_json::Value)> = labels.as_object().unwrap().iter().filter(|(_, l)| l["reviewed"] == true).collect();
            let imgs: Vec<image::DynamicImage> = items.iter().map(|(_, l)| image::open(set.join(l["file"].as_str().unwrap()))).collect::<Result<_, _>>()?;
            let log: screens_core::Log = Arc::new(|l: String| eprintln!("{l}"));
            let rated = screens_core::curate::rate(&ai, None, "", &imgs, 640, &log).await;
            let mut out = serde_json::Map::new();
            let (mut women_ok, mut n, mut minor) = (0, 0, 0);
            let mut per_tag: std::collections::BTreeMap<String, [u32; 3]> = Default::default();
            for ((key, l), r) in items.iter().zip(&rated) {
                let Some(r) = r else { continue };
                n += 1;
                women_ok += ((r.women >= 1) == (l["women"].as_u64().unwrap_or(0) >= 1)) as u32;
                minor += r.minor_risk as u32;
                for (t, v) in &r.tags {
                    let truth = l["tags"][t].as_bool().unwrap_or(false);
                    let e = per_tag.entry(format!("{}:{t}", l["style"].as_str().unwrap_or("?"))).or_default();
                    if *v && truth { e[0] += 1 } else if *v { e[1] += 1 } else if truth { e[2] += 1 }
                }
                out.insert((*key).clone(), serde_json::to_value(r)?);
            }
            std::fs::write(set.join("haiku_ratings.json"), serde_json::to_string_pretty(&out)?)?;
            println!("rated {n}/{}; woman in shot agrees with the labels on {women_ok}/{n}; minor_risk raised on {minor}", items.len());
            for (k, [tp, fp, fn_]) in per_tag {
                println!("  {k:<34} precision {:>3.0}%  recall {:>3.0}%  ({} true)", 100.0 * tp as f32 / (tp + fp).max(1) as f32, 100.0 * tp as f32 / (tp + fn_).max(1) as f32, tp + fn_);
            }
        }
        Cmd::Smoke { urls, seconds, show } => {
            let exe = chrome::ensure_chrome(&dir, |got, total| {
                if total > 0 && got % (8 << 20) < 65536 {
                    eprintln!("chrome: {} / {} MB", got >> 20, total >> 20);
                }
            })
            .await?;
            let host = chrome::ChromeHost::launch(&exe, &dir.join("profile"), !*show).await?;
            let mut tabs = Vec::new();
            for (i, url) in urls.iter().enumerate() {
                let t = host.open_tab(i, *show).await?;
                chrome::raw(&t.page, "Page.enable", json!({})).await?;
                chrome::raw(&t.page, "Page.addScriptToEvaluateOnNewDocument", json!({ "source": js::script("LIVENESS_JS") })).await?;
                chrome::raw(&t.page, "Page.addScriptToEvaluateOnNewDocument", json!({ "source": js::script("FOCUS_JS") })).await?;
                chrome::raw(&t.page, "Emulation.setFocusEmulationEnabled", json!({ "enabled": true })).await?;
                chrome::raw(&t.page, "Page.navigate", json!({ "url": url })).await?;
                tabs.push(t);
            }
            tokio::time::sleep(Duration::from_secs(8)).await;
            let gts: Vec<GameTab> = tabs.iter().map(|t| GameTab::new(t.page.clone())).collect();
            let mut before = Vec::new();
            for g in &gts {
                before.push(g.eval(js::PROBE_JS, false).await.and_then(|v| v["ticks"].as_f64()).unwrap_or(-1.0));
            }
            tokio::time::sleep(Duration::from_secs(*seconds)).await;
            for (i, g) in gts.iter().enumerate() {
                let probe = g.eval(js::PROBE_JS, false).await.unwrap_or_default();
                let ticks = probe["ticks"].as_f64().unwrap_or(-1.0);
                let gl = g.ev_named("WEBGL_JS", None).await;
                let raf = g.eval("new Promise(r => { let n = 0; const t0 = performance.now(); const f = () => { n++; if (performance.now() - t0 < 1000) requestAnimationFrame(f); else r(n); }; requestAnimationFrame(f); setTimeout(() => r(-n), 3000); })", true).await;
                println!("tab {i}: ticks {} -> {ticks}; rAF in 1s: {raf:?}", before[i]);
                let mut ms = Vec::new();
                for _ in 0..5 {
                    let t = std::time::Instant::now();
                    if let Ok(shot) = g.grab(None, 80, None).await {
                        ms.push(t.elapsed().as_millis());
                        let _ = std::fs::write(dir.join(format!("smoke-{i}.jpg")), &shot.jpeg);
                    }
                }
                println!(
                    "tab {i}: {:.1} fps over {seconds}s, visible={}, screenshot ms {:?}, gl={}",
                    (ticks - before[i]) / *seconds as f64,
                    probe["visible"],
                    ms,
                    gl.map(|v| v.to_string()).unwrap_or_default().chars().take(120).collect::<String>()
                );
            }
            println!("shots in {}", dir.display());
            for t in tabs {
                host.close_tab(t).await;
            }
            host.shutdown().await;
        }
    }
    Ok(())
}

/// One eval number: a percentage, how many cases it rests on, and which way is better.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct Metric {
    pct: f32,
    n: u32,
    higher_is_better: bool,
}

/// A number may get this many points worse before the gate fails.
const GATE_POINTS: f32 = 3.0;
/// Numbers resting on fewer cases than this are shown, not gated (one shot moves them a lot).
const GATE_MIN_CASES: u32 = 10;

/// The numbers worse than the baseline by more than GATE_POINTS (each with both values).
fn gate(old: &std::collections::BTreeMap<String, Metric>, new: &std::collections::BTreeMap<String, Metric>) -> Vec<String> {
    let mut out = Vec::new();
    for (k, o) in old {
        let Some(m) = new.get(k) else { continue };
        if o.n < GATE_MIN_CASES || m.n < GATE_MIN_CASES {
            continue;
        }
        let drop = if o.higher_is_better { o.pct - m.pct } else { m.pct - o.pct };
        if drop > GATE_POINTS {
            out.push(format!("{k}: {:.0}% -> {:.0}% ({} cases)", o.pct, m.pct, m.n));
        }
    }
    out
}

/// `eval`: the numbers of spec/screens-jev-rules.md section J, from the Rust models.
fn eval(set: &std::path::Path, models: &std::path::Path) -> Result<std::collections::BTreeMap<String, Metric>> {
    let mut metrics: std::collections::BTreeMap<String, Metric> = Default::default();
    let pct = |a: u32, b: u32| 100.0 * a as f32 / b.max(1) as f32;
    use screens_core::vision::{self, Vision};
    use std::collections::HashMap;
    let v = Vision::load(models)?;
    let read = |f: &str| -> Result<serde_json::Value> { Ok(serde_json::from_str(&std::fs::read_to_string(set.join(f))?)?) };
    let labels = read("labels.json")?;
    let t0 = std::time::Instant::now();
    // women found, per style
    let mut found: HashMap<String, [u32; 4]> = HashMap::new(); // tp, fn, fp, negatives
    let mut tags: HashMap<String, [u32; 3]> = HashMap::new(); // tp, fp, fn (style:tag)
    let mut n = 0;
    for (_, l) in labels.as_object().unwrap() {
        if l["reviewed"] != true {
            continue;
        }
        let img = image::open(set.join(l["file"].as_str().unwrap()))?;
        let a = v.analyze(&img)?;
        n += 1;
        let style = l["style"].as_str().unwrap_or("anime").to_string();
        let has = l["women"].as_u64().unwrap_or(0) >= 1;
        let e = found.entry(style.clone()).or_default();
        match (has, a.woman) {
            (true, true) => e[0] += 1,
            (true, false) => e[1] += 1,
            (false, true) => { e[2] += 1; e[3] += 1 }
            (false, false) => e[3] += 1,
        }
        for (tag, score) in &a.tags {
            let Some(truth) = l["tags"][tag].as_bool() else { continue };
            let got = *score >= 0.35;
            let t = tags.entry(format!("{style}:{tag}")).or_default();
            if got && truth { t[0] += 1 } else if got { t[1] += 1 } else if truth { t[2] += 1 }
        }
    }
    println!("{n} shots in {:.1}s ({:.0} ms a shot)", t0.elapsed().as_secs_f32(), t0.elapsed().as_millis() as f32 / n.max(1) as f32);
    for (style, [tp, fn_, fp, neg]) in &found {
        println!("{style}: women found {tp}/{} = {:.0}%, wrongly counted {fp}/{neg} = {:.0}%", tp + fn_, 100.0 * *tp as f32 / (tp + fn_).max(1) as f32, 100.0 * *fp as f32 / (*neg).max(1) as f32);
        metrics.insert(format!("{style}: women found"), Metric { pct: pct(*tp, tp + fn_), n: tp + fn_, higher_is_better: true });
        metrics.insert(format!("{style}: women wrongly counted"), Metric { pct: pct(*fp, *neg), n: *neg, higher_is_better: false });
    }
    let mut keys: Vec<_> = tags.keys().cloned().collect();
    keys.sort();
    for k in keys {
        let [tp, fp, fn_] = tags[&k];
        println!("  tag {k:<28} precision {:>3.0}%  recall {:>3.0}%", 100.0 * tp as f32 / (tp + fp).max(1) as f32, 100.0 * tp as f32 / (tp + fn_).max(1) as f32);
        metrics.insert(format!("tag {k} precision"), Metric { pct: pct(tp, tp + fp), n: tp + fp, higher_is_better: true });
        metrics.insert(format!("tag {k} recall"), Metric { pct: pct(tp, tp + fn_), n: tp + fn_, higher_is_better: true });
    }
    // same woman, on the owner's grouping of crops.json
    let crops = read("crops.json")?;
    let ids = read("identities.json")?;
    let answers = read("pair_answers.json").unwrap_or_default();
    let claude = read("claude_groups.json").unwrap_or_default();
    let mut parent: HashMap<String, String> = HashMap::new();
    fn find(p: &mut HashMap<String, String>, x: &str) -> String {
        let mut x = x.to_string();
        while let Some(y) = p.get(&x).cloned() { if y == x { break } x = y }
        x
    }
    let mut split = std::collections::HashSet::new();
    let mut unsure = std::collections::HashSet::new();
    let by_crop: HashMap<String, &serde_json::Value> = crops.as_array().unwrap().iter().map(|c| (c["crop"].as_str().unwrap().to_string(), c)).collect();
    for (k, a) in answers.as_object().into_iter().flatten() {
        let (x, y) = k.split_once('|').unwrap();
        let mut pair = [x.to_string(), y.to_string()];
        pair.sort();
        match a.as_str() {
            Some("same") => {
                let (Some(lx), Some(ly)) = (ids[x].as_str(), ids[y].as_str()) else { continue };
                let g = by_crop[x]["game"].as_str().unwrap();
                let (rx, ry) = (find(&mut parent, &format!("{g}/{lx}")), find(&mut parent, &format!("{g}/{ly}")));
                parent.insert(rx, ry);
            }
            Some("different") => { split.insert(pair); }
            _ => { unsure.insert(pair); }
        }
    }
    struct C { game: String, style3d: bool, who: String, crop: String, ccip: Vec<f32>, person: vision::Person }
    let mut cs: Vec<C> = Vec::new();
    for c in crops.as_array().unwrap() {
        let crop = c["crop"].as_str().unwrap().to_string();
        let Some(letter) = ids[&crop].as_str().filter(|l| *l != "X") else { continue };
        let game = c["game"].as_str().unwrap().to_string();
        let img = image::open(set.join(&crop))?.to_rgb8();
        let a = v.analyze(&image::DynamicImage::ImageRgb8(img.clone()))?;
        // the whole crop is the character: its own CCIP and CLIP
        let person = vision::Person { bx: [0.0, 0.0, 1.0, 1.0], female: 1.0, ccip: None, clip: a.clip.clone() };
        let ccip = v_ccip(&v, &img)?;
        let who = find(&mut parent, &format!("{game}/{letter}"));
        cs.push(C { game, style3d: c["style"] == "3d", who, crop, ccip, person });
    }
    for style3d in [false, true] {
        let (mut tp, mut fp, mut fn_) = (0, 0, 0);
        for i in 0..cs.len() {
            for j in i + 1..cs.len() {
                let (a, b) = (&cs[i], &cs[j]);
                if a.game != b.game || a.style3d != style3d {
                    continue;
                }
                let mut pair = [a.crop.clone(), b.crop.clone()];
                pair.sort();
                if unsure.contains(&pair) {
                    continue;
                }
                let truth = a.who == b.who && !split.contains(&pair);
                let d = v.ccip_difference(&a.ccip, &b.ccip)?;
                let cg = claude[&a.crop].as_str().is_some() && claude[&a.crop] == claude[&b.crop];
                let pred = vision::same_woman(style3d, d, &a.person, &b.person, cg);
                if pred && truth { tp += 1 } else if pred { fp += 1 } else if truth { fn_ += 1 }
            }
        }
        let style = if style3d { "3d" } else { "anime" };
        println!("{style}: same woman precision {:.0}%  recall {:.0}%", 100.0 * tp as f32 / (tp + fp).max(1) as f32, 100.0 * tp as f32 / (tp + fn_).max(1) as f32);
        metrics.insert(format!("{style}: same woman precision"), Metric { pct: pct(tp, tp + fp), n: tp + fp, higher_is_better: true });
        metrics.insert(format!("{style}: same woman recall"), Metric { pct: pct(tp, tp + fn_), n: tp + fn_, higher_is_better: true });
    }
    Ok(metrics)
}

fn v_ccip(v: &screens_core::vision::Vision, img: &image::RgbImage) -> Result<Vec<f32>> {
    v.ccip_of(img)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_gate_fails_only_on_a_real_drop() {
        let m = |pct: f32, n: u32, higher_is_better: bool| Metric { pct, n, higher_is_better };
        let old: std::collections::BTreeMap<String, Metric> = [
            ("precision".to_string(), m(90.0, 50, true)),
            ("wrongly counted".to_string(), m(10.0, 50, false)),
            ("few cases".to_string(), m(90.0, 5, true)),
        ]
        .into();
        let same = old.clone();
        assert!(gate(&old, &same).is_empty());
        let mut new = old.clone();
        new.insert("precision".into(), m(88.0, 50, true)); // 2 points: within
        new.insert("few cases".into(), m(40.0, 5, true)); // too few cases to gate
        assert!(gate(&old, &new).is_empty());
        new.insert("precision".into(), m(85.0, 50, true));
        new.insert("wrongly counted".into(), m(15.0, 50, false));
        assert_eq!(gate(&old, &new).len(), 2);
    }
}
