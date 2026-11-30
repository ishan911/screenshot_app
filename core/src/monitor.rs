//! What goes wrong while a game plays, and auto-repair of its missing files.
//!
//! Errors: the extension's sidepanel `addError` (HTTP >= 400, failed loads, JS
//! exceptions, console errors, log errors), with a missing file being a 403/404
//! under the game's own folder. Dialogs are accepted (an alert() holds the game
//! and every evaluate).
//!
//! Auto-repair: CDP Fetch holds every 403/404 under the game's folder (response
//! stage), held requests are batched (400 ms) into one `repair` call; the server
//! copies the files to Bunny and hands their bytes back (or the app reads big
//! ones from storage), and the held request is answered with them, so the game
//! never sees the 404 and the CDN's cached 404 does not matter. Restored files
//! answer the game for the rest of the session; files the original lacks too are
//! asked once. See bsfg spec/browser-screens.md, "Auto-repair".

use crate::api::{Api, FileBytes};
use crate::chrome::raw;
use crate::Log;
use chromiumoxide::cdp::browser_protocol::fetch::EventRequestPaused;
use chromiumoxide::cdp::browser_protocol::log::{EventEntryAdded, LogEntryLevel, LogEntrySource};
use chromiumoxide::cdp::browser_protocol::network::{EventLoadingFailed, EventRequestWillBeSent, EventResponseReceived};
use chromiumoxide::cdp::browser_protocol::page::{EventJavascriptDialogOpening, EventLoadEventFired};
use chromiumoxide::cdp::js_protocol::runtime::{ConsoleApiCalledType, EventConsoleApiCalled, EventExceptionThrown};
use chromiumoxide::Page;
use futures::StreamExt;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

#[derive(Debug, Clone, Serialize)]
pub struct GameError {
    pub kind: String,
    pub status: Option<i64>,
    pub url: Option<String>,
    pub text: Option<String>,
    pub count: u32,
}

#[derive(Default)]
struct State {
    errors: Vec<GameError>,
    index: HashMap<String, usize>,
    requests: HashMap<String, String>,
    restored: HashMap<String, FileBytes>,
    given_up: HashSet<String>,
    /// files the original does not have either (paths under the game's folder)
    upstream_missing: Vec<String>,
    restored_count: u32,
    load_events: u32,
    repair_failures: u32,
    /// (url, status) of every top-level or frame document loaded, in order
    documents: Vec<(String, i64)>,
}

#[derive(Clone)]
pub struct Monitor {
    state: Arc<Mutex<State>>,
    root: Option<String>,
    tasks: Arc<Mutex<Vec<JoinHandle<()>>>>,
}

struct Held {
    id: String,
    key: String,
}

impl Monitor {
    /// Watch `page`; with `repair` (a mirrored, repairable game), hold its 404s for repair.
    pub async fn attach(page: &Page, api: Api, game_id: u64, root: Option<String>, repair: bool, log: Log) -> anyhow::Result<Monitor> {
        let m = Monitor { state: Arc::default(), root: root.clone(), tasks: Arc::default() };
        for domain in ["Page.enable", "Runtime.enable", "Network.enable", "Log.enable"] {
            raw(page, domain, json!({})).await?;
        }
        let mut tasks = Vec::new();

        let mut ev = page.event_listener::<EventRequestWillBeSent>().await?;
        let s = m.state.clone();
        tasks.push(tokio::spawn(async move {
            while let Some(e) = ev.next().await {
                let mut st = s.lock().unwrap();
                if st.requests.len() > 5000 {
                    st.requests.clear();
                }
                st.requests.insert(e.request_id.inner().clone(), e.request.url.clone());
            }
        }));

        let mut ev = page.event_listener::<EventResponseReceived>().await?;
        let me = m.clone();
        tasks.push(tokio::spawn(async move {
            while let Some(e) = ev.next().await {
                if e.r#type == chromiumoxide::cdp::browser_protocol::network::ResourceType::Document {
                    let mut st = me.state.lock().unwrap();
                    if st.documents.len() < 50 {
                        st.documents.push((e.response.url.clone(), e.response.status));
                    }
                }
                if e.response.status >= 400 {
                    me.add(GameError { kind: "http".into(), status: Some(e.response.status), url: Some(e.response.url.clone()), text: None, count: 1 });
                }
            }
        }));

        let mut ev = page.event_listener::<EventLoadingFailed>().await?;
        let me = m.clone();
        tasks.push(tokio::spawn(async move {
            while let Some(e) = ev.next().await {
                if e.canceled == Some(true) {
                    continue;
                }
                let url = me.state.lock().unwrap().requests.get(e.request_id.inner()).cloned();
                let text = e.blocked_reason.as_ref().map(|b| format!("{b:?}")).unwrap_or_else(|| e.error_text.clone());
                me.add(GameError { kind: "net".into(), status: None, url, text: Some(text), count: 1 });
            }
        }));

        let mut ev = page.event_listener::<EventExceptionThrown>().await?;
        let me = m.clone();
        tasks.push(tokio::spawn(async move {
            while let Some(e) = ev.next().await {
                let d = &e.exception_details;
                let text = d.exception.as_ref().and_then(|x| x.description.clone()).unwrap_or_else(|| d.text.clone());
                let first = text.lines().next().unwrap_or("exception").to_string();
                let url = d.url.as_ref().map(|u| format!("{u}:{}", d.line_number + 1));
                me.add(GameError { kind: "js".into(), status: None, url, text: Some(first), count: 1 });
            }
        }));

        let mut ev = page.event_listener::<EventConsoleApiCalled>().await?;
        let me = m.clone();
        tasks.push(tokio::spawn(async move {
            while let Some(e) = ev.next().await {
                if matches!(e.r#type, ConsoleApiCalledType::Error | ConsoleApiCalledType::Assert) {
                    let text = e
                        .args
                        .iter()
                        .map(|a| a.value.as_ref().map(|v| v.to_string()).or(a.description.clone()).unwrap_or_default())
                        .collect::<Vec<_>>()
                        .join(" ");
                    // old (Python 2) Ren'Py web builds print the interpreter's verbose
                    // import / cleanup trace as errors: ~500 lines that filled the error
                    // list before the game's real errors came (Grandma's House 4)
                    if python_chatter(&text) {
                        continue;
                    }
                    me.add(GameError { kind: "console".into(), status: None, url: None, text: Some(text.chars().take(300).collect()), count: 1 });
                }
            }
        }));

        let mut ev = page.event_listener::<EventEntryAdded>().await?;
        let me = m.clone();
        tasks.push(tokio::spawn(async move {
            while let Some(e) = ev.next().await {
                // network entries repeat what Network.* already recorded
                if e.entry.level == LogEntryLevel::Error && e.entry.source != LogEntrySource::Network {
                    me.add(GameError { kind: "log".into(), status: None, url: e.entry.url.clone(), text: Some(e.entry.text.chars().take(300).collect()), count: 1 });
                }
            }
        }));

        let mut ev = page.event_listener::<EventJavascriptDialogOpening>().await?;
        let (p, l) = (page.clone(), log.clone());
        tasks.push(tokio::spawn(async move {
            while let Some(e) = ev.next().await {
                l(format!("Dialog accepted: {}", e.message.chars().take(120).collect::<String>()));
                let _ = raw(&p, "Page.handleJavaScriptDialog", json!({ "accept": true })).await;
            }
        }));

        let mut ev = page.event_listener::<EventLoadEventFired>().await?;
        let me = m.clone();
        tasks.push(tokio::spawn(async move {
            while ev.next().await.is_some() {
                me.state.lock().unwrap().load_events += 1;
            }
        }));

        if repair {
            if let Some(root) = root.clone() {
                raw(page, "Fetch.enable", json!({ "patterns": [{ "urlPattern": format!("{root}*"), "requestStage": "Response" }] })).await?;
                tasks.push(m.repairer(page.clone(), api, game_id, root, log.clone()).await?);
                log("Auto-repair on: missing game files are copied from the original while it plays.".into());
            }
        }

        *m.tasks.lock().unwrap() = tasks;
        Ok(m)
    }

    async fn repairer(&self, page: Page, api: Api, game_id: u64, root: String, log: Log) -> anyhow::Result<JoinHandle<()>> {
        let mut paused = page.event_listener::<EventRequestPaused>().await?;
        let (tx, mut rx) = mpsc::unbounded_channel::<Held>();
        let me = self.clone();
        let p = page.clone();

        // the listener: answer from memory, let through, or hold for the batch
        let listen = tokio::spawn(async move {
            while let Some(e) = paused.next().await {
                let id = e.request_id.inner().clone();
                let key = e.request.url.split('?').next().unwrap_or_default().to_string();
                let status = e.response_status_code.unwrap_or(0);
                let restored = me.state.lock().unwrap().restored.get(&key).cloned();
                if status != 404 && status != 403 {
                    continue_request(&p, &id).await;
                } else if let Some(file) = restored {
                    fulfil(&p, &id, &file).await;
                } else if key.ends_with("/favicon.ico") || me.state.lock().unwrap().given_up.contains(&key) {
                    continue_request(&p, &id).await;
                } else {
                    let _ = tx.send(Held { id, key });
                }
            }
        });

        let me = self.clone();
        Ok(tokio::spawn(async move {
            let _listen = listen;
            loop {
                let Some(first) = rx.recv().await else { break };
                // a game asks for files in bursts: one repair call for the burst
                tokio::time::sleep(Duration::from_millis(400)).await;
                let mut batch = vec![first];
                while let Ok(h) = rx.try_recv() {
                    batch.push(h);
                }
                me.repair_batch(&page, &api, game_id, &root, batch, &log).await;
            }
        }))
    }

    async fn repair_batch(&self, page: &Page, api: &Api, game_id: u64, root: &str, batch: Vec<Held>, log: &Log) {
        let mut keys: Vec<String> = batch.iter().map(|h| h.key.clone()).collect();
        keys.sort();
        keys.dedup();
        let rels: Vec<String> = keys.iter().map(|k| urlencoding::decode(&k[root.len().min(k.len())..]).map(|c| c.into_owned()).unwrap_or_default()).collect();

        // never leave the game waiting on us: 20 s, then the 404 goes through
        let result = tokio::time::timeout(Duration::from_secs(20), api.repair(game_id, &rels, None)).await;
        let result = match result {
            Ok(Ok(r)) => r,
            other => {
                let why = match other {
                    Ok(Err(e)) => e.to_string(),
                    _ => "timed out".into(),
                };
                for h in &batch {
                    continue_request(page, &h.id).await;
                }
                let fails = {
                    let mut st = self.state.lock().unwrap();
                    st.repair_failures += 1;
                    st.repair_failures
                };
                log(format!("Auto-repair failed: {why}"));
                if fails >= 3 {
                    let _ = raw(page, "Fetch.disable", json!({})).await;
                    log("Auto-repair turned off after 3 failures.".into());
                }
                return;
            }
        };

        let fixed: HashSet<&String> = result.fixed.iter().collect();
        let (mut restored, mut gone) = (0, 0);
        let mut failed: Vec<String> = result.failed.iter().map(|(k, v)| format!("{k}: {}", v.as_str().unwrap_or_default())).collect();
        for (key, rel) in keys.iter().zip(&rels) {
            let mut file = result.files.get(rel).and_then(|f| {
                Some(FileBytes { content_type: f["type"].as_str()?.to_string(), base64: f["base64"].as_str()?.to_string() })
            });
            if file.is_none() && fixed.contains(rel) {
                // too big to come back inline: read it from storage (no CDN, no cached 404)
                match api.file(game_id, rel).await {
                    Ok(f) => file = Some(f),
                    Err(e) => failed.push(format!("{rel}: read back: {e}")),
                }
            }
            let mut st = self.state.lock().unwrap();
            match file {
                Some(f) => {
                    st.restored.insert(key.clone(), f);
                    st.restored_count += 1;
                    restored += 1;
                }
                None => {
                    // asked once per session: a 404 the game repeats is not a new repair
                    st.given_up.insert(key.clone());
                    if !result.failed.contains_key(rel) {
                        gone += 1;
                        if !st.upstream_missing.contains(rel) {
                            st.upstream_missing.push(rel.clone());
                        }
                    }
                }
            }
        }
        for h in &batch {
            let file = self.state.lock().unwrap().restored.get(&h.key).cloned();
            match file {
                Some(f) => fulfil(page, &h.id, &f).await,
                None => continue_request(page, &h.id).await,
            }
        }
        self.state.lock().unwrap().repair_failures = 0;
        log(format!(
            "Auto-repair: {} asked, {restored} restored{}.",
            keys.len(),
            if gone > 0 { format!(", {gone} missing on the original too") } else { String::new() }
        ));
        for f in failed {
            log(format!("  failed {f}"));
        }
    }

    fn add(&self, e: GameError) {
        let key = format!("{}|{:?}|{}|{}", e.kind, e.status, e.url.as_deref().unwrap_or(""), e.text.as_deref().unwrap_or(""));
        let mut st = self.state.lock().unwrap();
        if let Some(&i) = st.index.get(&key) {
            st.errors[i].count += 1;
        } else if st.errors.len() < 500 {
            let i = st.errors.len();
            st.errors.push(e);
            st.index.insert(key, i);
        }
    }

    pub fn is_missing_file(&self, e: &GameError) -> bool {
        let Some(root) = &self.root else { return false };
        let url = e.url.as_deref().unwrap_or("");
        let key = url.split('?').next().unwrap_or("");
        e.kind == "http"
            && matches!(e.status, Some(403 | 404))
            && url.starts_with(root.as_str())
            && !key.ends_with("/favicon.ico")
            && !self.state.lock().unwrap().given_up.contains(key)
            && !self.state.lock().unwrap().restored.contains_key(key)
    }

    /// Missing files the game has already seen fail (and which are not restored or given up).
    pub fn missing(&self) -> Vec<String> {
        let errors = self.state.lock().unwrap().errors.clone();
        errors.iter().filter(|e| self.is_missing_file(e)).filter_map(|e| e.url.clone()).collect()
    }

    /// Restored files the game had already seen as 404 (it gave up on them): reload for them.
    pub fn restored_after_404(&self) -> usize {
        let st = self.state.lock().unwrap();
        st.errors
            .iter()
            .filter(|e| e.kind == "http" && e.url.as_deref().map(|u| st.restored.contains_key(u.split('?').next().unwrap_or(""))).unwrap_or(false))
            .count()
    }

    pub fn errors(&self) -> Vec<GameError> {
        self.state.lock().unwrap().errors.clone()
    }

    /// For the run record: missing files marked as such.
    pub fn errors_for_server(&self) -> Vec<Value> {
        self.errors()
            .iter()
            .take(200)
            .map(|e| {
                json!({
                    "kind": if self.is_missing_file(e) { "missing" } else { e.kind.as_str() },
                    "status": e.status,
                    "url": e.url.as_ref().map(|u| u.chars().take(500).collect::<String>()),
                    "text": e.text.as_ref().map(|t| t.chars().take(300).collect::<String>()),
                    "count": e.count,
                })
            })
            .collect()
    }

    /// The status the game's own page came with: the first document whose URL is `url`
    /// (fragment and query ignored), else the first document at all.
    pub fn document_status(&self, url: &str) -> Option<i64> {
        let base = |u: &str| u.split(['#', '?']).next().unwrap_or("").trim_end_matches('/').to_string();
        let want = base(url);
        let st = self.state.lock().unwrap();
        st.documents.iter().find(|(u, _)| base(u) == want).or(st.documents.first()).map(|(_, s)| *s)
    }

    pub fn clear_documents(&self) {
        self.state.lock().unwrap().documents.clear();
    }

    /// Requests that failed (HTTP >= 400 or no answer), for the run's report.
    pub fn failed_requests(&self) -> usize {
        self.state.lock().unwrap().errors.iter().filter(|e| e.kind == "http" || e.kind == "net").map(|e| e.count as usize).sum()
    }

    /// Game files auto-repair asked the original for and it did not have.
    pub fn missing_upstream(&self) -> Vec<String> {
        self.state.lock().unwrap().upstream_missing.clone()
    }

    pub fn restored_count(&self) -> u32 {
        self.state.lock().unwrap().restored_count
    }

    pub fn load_events(&self) -> u32 {
        self.state.lock().unwrap().load_events
    }

    pub fn clear_errors(&self) {
        let mut st = self.state.lock().unwrap();
        st.errors.clear();
        st.index.clear();
    }

    pub fn detach(&self) {
        for t in self.tasks.lock().unwrap().drain(..) {
            t.abort();
        }
    }
}

async fn continue_request(page: &Page, id: &str) {
    let _ = raw(page, "Fetch.continueRequest", json!({ "requestId": id })).await;
}

async fn fulfil(page: &Page, id: &str, file: &FileBytes) {
    let _ = raw(page, "Fetch.fulfillRequest", json!({
        "requestId": id,
        "responseCode": 200,
        "responseHeaders": [
            { "name": "Content-Type", "value": file.content_type },
            { "name": "Access-Control-Allow-Origin", "value": "*" },
            { "name": "Cache-Control", "value": "no-store" },
        ],
        "body": file.base64,
    }))
    .await;
}

/// The Python interpreter's verbose trace (`import os # precompiled from ...`,
/// `# cleanup[1] _ast`), printed to the console as errors by old Ren'Py web builds.
fn python_chatter(text: &str) -> bool {
    let t = text.trim().trim_matches('"').trim_start();
    (t.starts_with("import ") && t.contains(" # ")) || t.starts_with("# ") || t.starts_with("#cleanup")
}

#[cfg(test)]
mod chatter_tests {
    #[test]
    fn python_verbose_trace_is_not_an_error() {
        assert!(super::python_chatter("\"import os # precompiled from /lib/python2.7/os.pyo\""));
        assert!(super::python_chatter("\"# cleanup[1] _ast\""));
        assert!(!super::python_chatter("\"Exception: Could not load image\""));
        assert!(!super::python_chatter("import failed"));
    }
}
