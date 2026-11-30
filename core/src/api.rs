//! The bsfg screens API (routes/api.php, prefix `screens`), as the admin whose
//! token the app holds. See bsfg spec/browser-screens.md.

use anyhow::{anyhow, Result};
use base64::Engine as _;
use reqwest::{multipart, Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Game {
    pub id: u64,
    pub name: String,
    #[serde(default)]
    pub slug: String,
    #[serde(default)]
    pub play_url: Option<String>,
    #[serde(default)]
    pub engine: Option<String>,
    #[serde(default)]
    pub mirrored: bool,
    #[serde(default)]
    pub repairable: bool,
    #[serde(default)]
    pub repair_note: Option<String>,
    #[serde(default)]
    pub edit_url: Option<String>,
    #[serde(default)]
    pub screenshots: u32,
    #[serde(default)]
    pub captured: u32,
    /// Why the screens player may not play it (published / approved), or None.
    #[serde(default)]
    pub not_playable: Option<String>,
    /// published or approved: played only when picked by hand (Play now)
    #[serde(default)]
    pub approved: bool,
}

impl Game {
    /// The game's folder on our CDN, with a trailing slash: the files repair can bring back.
    pub fn root(&self) -> Option<String> {
        let url = self.play_url.as_deref()?.split('?').next()?;
        Some(url[..=url.rfind('/')?].to_string())
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Claim {
    pub item_id: u64,
    pub attempt: u32,
    pub game: Game,
    #[serde(default)]
    pub memory: serde_json::Map<String, Value>,
    /// clicks that worked in related games (same developer or series)
    #[serde(default)]
    pub related_memory: serde_json::Map<String, Value>,
    /// picked by hand (Play now): an approved / published game is played too; passed on
    /// with the run and its upload
    #[serde(default)]
    pub allow_approved: bool,
}

/// A row of the games list (`GET app/games`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GameRow {
    pub id: u64,
    pub name: String,
    pub slug: String,
    pub engine: Option<String>,
    pub thumb: Option<String>,
    pub screenshots: u32,
    pub captured: u32,
    pub mirrored: bool,
    pub repairable: bool,
    pub last_run: Option<Value>,
    pub queue: Option<Value>,
    /// published or approved (listed with `approved=1`; played only by hand)
    #[serde(default)]
    pub approved: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GamePage {
    pub data: Vec<GameRow>,
    pub meta: Value,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct RepairResult {
    #[serde(default)]
    pub fixed: Vec<String>,
    #[serde(default)]
    pub missing: Vec<String>,
    #[serde(default, deserialize_with = "map_or_empty_list")]
    pub failed: serde_json::Map<String, Value>,
    /// rel path -> {type, base64}
    #[serde(default, deserialize_with = "map_or_empty_list")]
    pub files: serde_json::Map<String, Value>,
}

/// PHP's json_encode writes an empty associative array as `[]`, not `{}`: every
/// repair with no failed file was read as an error ("invalid type: sequence,
/// expected a map") and auto-repair switched itself off.
fn map_or_empty_list<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<serde_json::Map<String, Value>, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::Object(m) => m,
        _ => serde_json::Map::new(),
    })
}

#[derive(Debug, Clone)]
pub struct FileBytes {
    pub content_type: String,
    pub base64: String,
}

/// The server is building its games list for the first time: ask again in a while.
#[derive(Debug, thiserror::Error)]
#[error("preparing")]
pub struct Preparing;

/// A call refused by the AI cap: the player goes on rules-only.
#[derive(Debug, thiserror::Error)]
#[error("AI cap reached: {0}")]
pub struct AiCapped(pub String);

#[derive(Clone)]
pub struct Api {
    http: reqwest::Client,
    server: String,
    token: String,
}

impl Api {
    pub fn new(server: &str, token: &str) -> Result<Self> {
        Ok(Api {
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(180))
                // Apache closes idle keep-alive connections after ~5 s; a pooled one reused
                // after that fails with "connection closed before message completed"
                .pool_idle_timeout(Duration::from_secs(2))
                .user_agent(concat!("bsfg-screens-app/", env!("CARGO_PKG_VERSION")))
                .build()?,
            server: server.trim_end_matches('/').to_string(),
            token: token.to_string(),
        })
    }

    fn url(&self, path: &str) -> String {
        format!("{}/api/screens{}", self.server, path)
    }

    async fn send(&self, method: Method, path: &str, body: Option<Value>) -> Result<(StatusCode, Value)> {
        match self.send_once(method.clone(), path, body.clone()).await {
            // a connection the server had already closed: reads are safe to send again
            // never the games list: a slow list re-sent at once doubles the server's load
            Err(e) if (method == Method::GET || method == Method::PUT) && !path.starts_with("/app/games") && e.to_string().contains("connection closed") => {
                self.send_once(method, path, body).await
            }
            other => other,
        }
    }

    async fn send_once(&self, method: Method, path: &str, body: Option<Value>) -> Result<(StatusCode, Value)> {
        let mut req = self.http.request(method, self.url(path)).bearer_auth(&self.token).header("Accept", "application/json");
        if let Some(b) = body {
            req = req.json(&b);
        }
        let t = std::time::Instant::now();
        let res = req.send().await.map_err(|e| {
            let mut why = e.to_string();
            let mut src = std::error::Error::source(&e);
            while let Some(s) = src {
                why = format!("{why}: {s}");
                src = s.source();
            }
            let kind = if e.is_timeout() { "timed out" } else if e.is_connect() { "could not connect" } else { "no answer" };
            anyhow!("{path}: {kind} after {:.0}s ({why})", t.elapsed().as_secs_f64())
        })?;
        let status = res.status();
        let text = res.text().await.unwrap_or_default();
        let value = if text.is_empty() { Value::Null } else { serde_json::from_str(&text).unwrap_or(Value::String(text)) };
        Ok((status, value))
    }

    async fn call(&self, method: Method, path: &str, body: Option<Value>) -> Result<Value> {
        let (status, value) = self.send(method, path, body).await?;
        if !status.is_success() {
            let msg = value.get("message").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| value.to_string());
            return Err(match status {
                StatusCode::UNAUTHORIZED => anyhow!("token rejected: connect again from the admin's Screens app page"),
                _ => anyhow!("{path}: HTTP {status}: {msg}"),
            });
        }
        Ok(value)
    }

    pub async fn me(&self) -> Result<Value> {
        self.call(Method::GET, "/me", None).await
    }

    pub async fn game(&self, id: u64) -> Result<Game> {
        self.game_for(id, false).await
    }

    /// The game, judged as playable by hand (`allow_approved`) or by the queue.
    pub async fn game_for(&self, id: u64, allow_approved: bool) -> Result<Game> {
        let q = if allow_approved { "?allow_approved=1" } else { "" };
        Ok(serde_json::from_value(self.call(Method::GET, &format!("/games/{id}{q}"), None).await?)?)
    }

    /// The games list. `Err(Preparing)` while the server builds its list the first time.
    pub async fn games(&self, query: &[(&str, String)]) -> Result<GamePage> {
        let qs = query.iter().map(|(k, v)| format!("{k}={}", urlencoding::encode(v))).collect::<Vec<_>>().join("&");
        let (status, value) = self.send(Method::GET, &format!("/app/games?{qs}"), None).await?;
        if status == StatusCode::SERVICE_UNAVAILABLE && value["preparing"].as_bool() == Some(true) {
            return Err(Preparing.into());
        }
        if !status.is_success() {
            return Err(anyhow!("games: HTTP {status}: {}", value["message"].as_str().unwrap_or(&value.to_string())));
        }
        Ok(serde_json::from_value(value)?)
    }

    pub async fn queue(&self, game_ids: &[u64]) -> Result<u64> {
        let v = self.call(Method::POST, "/queue", Some(json!({ "game_ids": game_ids }))).await?;
        Ok(v["queued"].as_u64().unwrap_or(0))
    }

    /// The next game for a worker, or None when the queue is empty.
    pub async fn claim(&self, machine: &str) -> Result<Option<Claim>> {
        let (status, value) = self.send(Method::POST, "/queue/claim", Some(json!({ "machine": machine }))).await?;
        match status {
            StatusCode::NO_CONTENT => Ok(None),
            s if s.is_success() => Ok(Some(serde_json::from_value(value)?)),
            s => Err(anyhow!("claim: HTTP {s}: {value}")),
        }
    }

    /// "Play now": this game claimed for this worker, so no other machine's worker gets
    /// it from the queue meanwhile. None when another worker plays it now. A server
    /// without the route (older): played unclaimed, as before.
    pub async fn claim_game(&self, game_id: u64, machine: &str) -> Result<Option<Claim>> {
        let (status, value) = self.send(Method::POST, "/queue/claim-game", Some(json!({ "game_id": game_id, "machine": machine }))).await?;
        match status {
            StatusCode::CONFLICT => Ok(None),
            // an older server: no such route (a missing game says "No query results")
            StatusCode::NOT_FOUND if value["message"].as_str().is_some_and(|m| m.contains("route")) => {
                Ok(Some(Claim { item_id: 0, attempt: 1, game: self.game(game_id).await?, memory: Default::default(), related_memory: Default::default(), allow_approved: false }))
            }
            s if s.is_success() => Ok(Some(serde_json::from_value(value)?)),
            s => Err(anyhow!("claim game {game_id}: HTTP {s}: {value}")),
        }
    }

    /// The worker still plays this item: its claim does not expire on the server.
    pub async fn touch(&self, item_id: u64) -> Result<()> {
        self.call(Method::POST, &format!("/queue/{item_id}/touch"), Some(json!({}))).await?;
        Ok(())
    }

    /// `fatal`: the game cannot be played as it is: failed now, no retries.
    pub async fn done(&self, item_id: u64, ok: bool, error: Option<&str>, fatal: bool) -> Result<()> {
        self.call(Method::POST, &format!("/queue/{item_id}/done"), Some(json!({ "ok": ok, "error": error, "fatal": fatal }))).await?;
        Ok(())
    }

    pub async fn start_run(&self, game_id: u64, allow_approved: bool) -> Result<u64> {
        let v = self.call(Method::POST, &format!("/games/{game_id}/runs"), Some(json!({ "allow_approved": allow_approved }))).await?;
        v["run_id"].as_u64().ok_or_else(|| anyhow!("no run_id"))
    }

    pub async fn update_run(&self, run_id: u64, body: Value) -> Result<Value> {
        self.call(Method::PATCH, &format!("/runs/{run_id}"), Some(body)).await
    }

    /// Games skipped because their original is missing game files too.
    pub async fn broken(&self) -> Result<Value> {
        self.call(Method::GET, "/app/broken", None).await
    }

    /// "Play again": clears a game's broken-at-the-source flag.
    pub async fn unbreak(&self, game_id: u64) -> Result<()> {
        self.call(Method::DELETE, &format!("/app/broken/{game_id}"), None).await?;
        Ok(())
    }

    /// One shot per request (PHP's upload limits). `total` with `replace`: the server
    /// keeps a better gallery (answer `kept_existing`).
    pub async fn upload_shot(
        &self,
        game_id: u64,
        run_id: u64,
        jpeg: Vec<u8>,
        alt: Option<&str>,
        start: usize,
        replace_total: Option<usize>,
        better: bool,
        allow_approved: bool,
    ) -> Result<Value> {
        let mut form = multipart::Form::new()
            .part("shots[]", multipart::Part::bytes(jpeg).file_name(format!("shot-{start}.jpg")).mime_str("image/jpeg")?)
            .text("run_id", run_id.to_string())
            .text("start", start.to_string());
        if allow_approved {
            form = form.text("allow_approved", "1");
        }
        if let Some(a) = alt {
            form = form.text("alts[]", a.to_string());
        }
        if let Some(total) = replace_total {
            form = form.text("replace", "1").text("total", total.to_string());
            if better {
                form = form.text("better", "1");
            }
        }
        let res = self
            .http
            .post(self.url(&format!("/games/{game_id}/screenshots")))
            .bearer_auth(&self.token)
            .header("Accept", "application/json")
            .multipart(form)
            .send()
            .await?;
        let status = res.status();
        let v: Value = res.json().await.unwrap_or(Value::Null);
        if !status.is_success() {
            return Err(anyhow!("upload: HTTP {status}: {v}"));
        }
        Ok(v)
    }

    pub async fn repair(&self, game_id: u64, paths: &[String], aliases: Option<Value>) -> Result<RepairResult> {
        let mut body = json!({ "paths": paths, "inline": true });
        if let Some(a) = aliases {
            body["aliases"] = a;
        }
        Ok(serde_json::from_value(self.call(Method::POST, &format!("/games/{game_id}/repair"), Some(body)).await?)?)
    }

    /// A mirror file read from storage (no CDN, no cached 404).
    pub async fn file(&self, game_id: u64, rel: &str) -> Result<FileBytes> {
        let res = self
            .http
            .get(self.url(&format!("/games/{game_id}/file?path={}", urlencoding::encode(rel))))
            .bearer_auth(&self.token)
            .send()
            .await?;
        if !res.status().is_success() {
            return Err(anyhow!("file {rel}: HTTP {}", res.status()));
        }
        let content_type = res
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("application/octet-stream")
            .to_string();
        let bytes = res.bytes().await?;
        Ok(FileBytes { content_type, base64: base64::engine::general_purpose::STANDARD.encode(bytes) })
    }

    /// An image of the gallery (its public URL).
    pub async fn image(&self, url: &str) -> Result<Vec<u8>> {
        let res = self.http.get(url).send().await?;
        if !res.status().is_success() {
            return Err(anyhow!("image: HTTP {}", res.status()));
        }
        Ok(res.bytes().await?.to_vec())
    }

    /// The game's gallery as it stands (play order).
    pub async fn screenshots(&self, game_id: u64) -> Result<Value> {
        self.call(Method::GET, &format!("/games/{game_id}/screenshots"), None).await
    }

    /// A run's gallery choice, one row per candidate (decision, reason, features).
    pub async fn put_candidates(&self, run_id: u64, rows: &[Value]) -> Result<()> {
        self.call(Method::POST, &format!("/runs/{run_id}/candidates"), Some(json!({ "candidates": rows }))).await?;
        Ok(())
    }

    pub async fn put_memory(&self, game_id: u64, memory: Value, forget: Vec<String>) -> Result<()> {
        self.call(Method::PUT, &format!("/games/{game_id}/memory"), Some(json!({ "memory": memory, "forget": forget }))).await?;
        Ok(())
    }

    /// Jev through the server. `Err(AiCapped)` past a cap.
    pub async fn jev(&self, body: Value) -> Result<Value> {
        self.ai("/ai/jev", body).await.map(|v| v["answers"].clone())
    }

    /// Claude through the server: a Messages API request; the answer as Anthropic sent it.
    pub async fn claude(&self, run_id: Option<u64>, purpose: &str, request: Value) -> Result<Value> {
        self.ai("/ai/claude", json!({ "run_id": run_id, "purpose": purpose, "request": request })).await
    }

    async fn ai(&self, path: &str, body: Value) -> Result<Value> {
        let (status, value) = self.send(Method::POST, path, Some(body)).await?;
        if status == StatusCode::TOO_MANY_REQUESTS && value["cap"].as_bool() == Some(true) {
            return Err(AiCapped(value["message"].as_str().unwrap_or("cap").to_string()).into());
        }
        if !status.is_success() {
            return Err(anyhow!("{path}: HTTP {status}: {}", value["message"].as_str().unwrap_or(&value.to_string())));
        }
        Ok(value)
    }

    /// A call made straight to Jev / Claude, for the server's log, cost and caps.
    pub async fn report_ai(&self, body: Value) -> Result<Value> {
        self.call(Method::POST, "/ai/usage", Some(body)).await
    }

    pub async fn ai_usage(&self) -> Result<Value> {
        self.call(Method::GET, "/ai/usage", None).await
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn repair_result_reads_php_empty_arrays() {
        let r: super::RepairResult = serde_json::from_str(r#"{"fixed":["a.png"],"missing":[],"failed":[],"ignored":[],"files":[]}"#).unwrap();
        assert_eq!(r.fixed, vec!["a.png"]);
        assert!(r.failed.is_empty() && r.files.is_empty());
        let r: super::RepairResult = serde_json::from_str(r#"{"fixed":[],"failed":{"b.png":"HTTP 500"},"files":{"a.png":{"type":"image/png","base64":"eA=="}}}"#).unwrap();
        assert_eq!(r.failed.len(), 1);
        assert_eq!(r.files.len(), 1);
    }
}
