//! Jev and Claude, called straight from the app with keys kept in this machine's
//! keychain, or through the server's proxy when the app has no key of its own.
//!
//! Direct saves a round trip through the site (1–2 s, more when the server is
//! busy) and avoids it altogether when the site is slow. Each direct call is
//! reported to the server afterwards, off the play path, so the run's AI cost, the
//! daily caps and the admin's spend stay right; the per-run caps are kept here.

use crate::api::{AiCapped, Api};
use anyhow::{anyhow, Result};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const JEV_URL: &str = "https://api.typesafe.ai/v1/systemone";
pub const JEV_MODEL: &str = "jev-1.14.0";
pub const CLAUDE_URL: &str = "https://api.anthropic.com/v1/messages";
pub const DEFAULT_CLAUDE_MODEL: &str = "claude-sonnet-5-5";

/// Claude cannot be used with this account: no credit, a spend cap, billing, or the
/// key refused. Not a passing error: Claude stays off for the whole app (every run,
/// every machine slot) until a recheck or a new key.
#[derive(Debug)]
pub struct AiAccount(pub String);

impl std::fmt::Display for AiAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Claude off: {}", self.0)
    }
}

impl std::error::Error for AiAccount {}

/// How long Claude stays off after an account error before one call tries again.
pub const ACCOUNT_RECHECK: Duration = Duration::from_secs(30 * 60);

struct Down {
    reason: String,
    retry_at: Instant,
}

/// Claude off for the whole app (see AiAccount); the window shows it and a
/// notification tells it once (app/src/main.rs watches `claude_down`).
static CLAUDE_DOWN: Mutex<Option<Down>> = Mutex::new(None);

/// Why Claude is off for this app now, or None.
pub fn claude_down() -> Option<String> {
    CLAUDE_DOWN.lock().unwrap().as_ref().map(|d| d.reason.clone())
}

/// The next call tries again now (a new key was saved).
pub fn claude_recheck() {
    if let Some(d) = CLAUDE_DOWN.lock().unwrap().as_mut() {
        d.retry_at = Instant::now();
    }
}

/// Off, and not yet time to try again: the reason.
fn claude_down_now() -> Option<String> {
    CLAUDE_DOWN.lock().unwrap().as_ref().filter(|d| Instant::now() < d.retry_at).map(|d| d.reason.clone())
}

fn set_claude_down(reason: &str) {
    *CLAUDE_DOWN.lock().unwrap() = Some(Down { reason: reason.to_string(), retry_at: Instant::now() + ACCOUNT_RECHECK });
}

fn clear_claude_down() {
    CLAUDE_DOWN.lock().unwrap().take();
}

/// An Anthropic error that is about the account, not the call: what to tell the
/// admin. From the API's error docs: 400 at a spend limit or with no credit, 402
/// billing, 401 / 403 the key, 429 `enforced_spend_limit_reached` (a monthly cap:
/// it keeps failing until the cap resets, unlike a rate limit).
pub(crate) fn account_problem(status: u16, v: &Value) -> Option<String> {
    let msg = v["error"]["message"].as_str().unwrap_or("").to_lowercase();
    match status {
        401 => Some("the Anthropic key was refused (revoked, expired or mistyped)".into()),
        402 => Some("billing problem on the Anthropic account (check its payment details)".into()),
        403 => Some("the Anthropic key may not use this model or workspace".into()),
        429 if v["error"]["details"]["error_code"] == "enforced_spend_limit_reached" => Some("the Anthropic account reached its monthly spend cap".into()),
        400 if msg.contains("credit balance") => Some("the Anthropic credit balance is too low".into()),
        400 if msg.contains("spend limit") || msg.contains("usage limit") => Some("the Anthropic account reached a spend limit".into()),
        _ => None,
    }
}

#[derive(Default, Clone)]
pub struct Keys {
    pub jev: Option<String>,
    pub anthropic: Option<String>,
    pub model: Option<String>,
}

/// Never prints a key: only whether it is there.
impl std::fmt::Debug for Keys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Keys")
            .field("jev", &self.jev.as_ref().map(|_| "set"))
            .field("anthropic", &self.anthropic.as_ref().map(|_| "set"))
            .field("model", &self.model)
            .finish()
    }
}

/// Today's totals and the caps, from the server (`GET/POST ai/usage`).
#[derive(Default, Clone, Debug)]
struct Caps {
    jev_calls: u64,
    jev_daily: u64,
    claude_usd: f64,
    claude_daily: f64,
    jev_run: u32,
    claude_run: u32,
}

pub struct AiClient {
    api: Api,
    http: reqwest::Client,
    keys: Keys,
    caps: Arc<Mutex<Option<Caps>>>,
    run_jev: AtomicU32,
    run_claude: AtomicU32,
}

impl AiClient {
    pub fn new(api: Api, keys: Keys) -> Self {
        AiClient {
            api,
            http: reqwest::Client::builder().build().expect("http client"),
            keys,
            caps: Arc::new(Mutex::new(None)),
            run_jev: AtomicU32::new(0),
            run_claude: AtomicU32::new(0),
        }
    }

    pub fn api(&self) -> &Api {
        &self.api
    }

    pub fn model(&self) -> String {
        self.keys.model.clone().filter(|m| !m.is_empty()).unwrap_or_else(|| DEFAULT_CLAUDE_MODEL.into())
    }

    pub fn direct_jev(&self) -> bool {
        self.keys.jev.as_deref().map(|k| !k.is_empty()).unwrap_or(false)
    }

    pub fn direct_claude(&self) -> bool {
        self.keys.anthropic.as_deref().map(|k| !k.is_empty()).unwrap_or(false)
    }

    /// Fresh totals and caps (at a game's start; reports refresh them too).
    pub async fn refresh_caps(&self) {
        if let Ok(v) = self.api.ai_usage().await {
            self.set_caps(&v);
        }
    }

    fn set_caps(&self, v: &Value) {
        set_caps(&self.caps, v);
    }

    /// The caps the server holds, applied here for direct calls.
    fn check_cap(&self, jev: bool) -> Result<()> {
        let caps = self.caps.lock().unwrap().clone().unwrap_or(Caps { jev_daily: u64::MAX, claude_daily: f64::MAX, jev_run: 300, claude_run: 20, ..Default::default() });
        if jev {
            if self.run_jev.load(Ordering::Relaxed) >= caps.jev_run {
                return Err(AiCapped(format!("Jev cap for this run reached ({} calls)", caps.jev_run)).into());
            }
            if caps.jev_calls >= caps.jev_daily {
                return Err(AiCapped(format!("daily Jev cap reached ({} calls)", caps.jev_daily)).into());
            }
        } else {
            if self.run_claude.load(Ordering::Relaxed) >= caps.claude_run {
                return Err(AiCapped(format!("Claude cap for this run reached ({} calls)", caps.claude_run)).into());
            }
            if caps.claude_usd >= caps.claude_daily {
                return Err(AiCapped(format!("daily Claude cap reached (${:.2})", caps.claude_daily)).into());
            }
        }
        Ok(())
    }

    /// Report a direct call to the server, in the background; its answer (today's
    /// totals) refreshes the caps.
    fn report(&self, body: Value) {
        let (api, caps) = (self.api.clone(), self.caps.clone());
        tokio::spawn(async move {
            if let Ok(v) = api.report_ai(body).await {
                set_caps(&caps, &v);
            }
        });
    }

    /// Jev: `body` as the proxy takes it ({run_id, game_id, purpose, state, questions,
    /// assets}). Answers, and "direct" / "via server".
    pub async fn jev(&self, body: Value) -> Result<(Value, &'static str)> {
        let Some(key) = self.keys.jev.clone().filter(|k| !k.is_empty()) else {
            return Ok((self.api.jev(body).await?, "via server"));
        };
        self.check_cap(true)?;
        let mut req = json!({ "model": JEV_MODEL, "state": body["state"], "questions": body["questions"] });
        let images = body.get("assets").map(|a| a.as_object().map(|o| !o.is_empty()).unwrap_or(false)).unwrap_or(false);
        if images {
            req["assets"] = body["assets"].clone();
        }
        let boxes = body["questions"].as_object().map(|q| q.values().any(|v| v["type"] == "box")).unwrap_or(false);
        let mut answer = None;
        for attempt in 0..3 {
            let mut r = self.http.post(JEV_URL).bearer_auth(&key).timeout(Duration::from_secs(30)).json(&req);
            if images || boxes {
                r = r.header("TypeSafe-Danger-Zone-Images", "true");
            }
            let res = r.send().await.map_err(|e| anyhow!("Jev did not answer: {e}"))?;
            let status = res.status();
            if status.as_u16() == 429 && attempt < 2 {
                let wait = res.headers().get("retry-after").and_then(|v| v.to_str().ok()).and_then(|v| v.parse::<f64>().ok()).unwrap_or(2f64.powi(attempt));
                tokio::time::sleep(Duration::from_secs_f64(wait.min(20.0))).await;
                continue;
            }
            let text = res.text().await.unwrap_or_default();
            if !status.is_success() {
                return Err(anyhow!("Jev: HTTP {status}: {}", text.chars().take(300).collect::<String>()));
            }
            answer = Some(serde_json::from_str::<Value>(&text).map(|v| v["answers"].clone()).unwrap_or(Value::Null));
            break;
        }
        let answers = answer.ok_or_else(|| anyhow!("Jev: rate limited"))?;
        self.run_jev.fetch_add(1, Ordering::Relaxed);
        if let Some(c) = self.caps.lock().unwrap().as_mut() {
            c.jev_calls += 1;
        }
        self.report(json!({ "run_id": body["run_id"], "game_id": body["game_id"], "kind": "jev", "purpose": body["purpose"], "model": JEV_MODEL }));
        Ok((answers, "direct"))
    }

    /// Claude: a Messages API request (with `betas`); the answer as Anthropic sent it,
    /// and "direct" / "via server".
    pub async fn claude(&self, run_id: Option<u64>, purpose: &str, mut request: Value, timeout: Duration) -> Result<(Value, &'static str)> {
        if request.get("model").map(|m| m.is_null()).unwrap_or(true) {
            request["model"] = json!(self.model());
        }
        cache_system(&mut request);
        let Some(key) = self.keys.anthropic.clone().filter(|k| !k.is_empty()) else {
            return Ok((self.api.claude(run_id, purpose, request).await?, "via server"));
        };
        self.check_cap(false)?;
        // off for the app after an account error: no call until the recheck (Settings'
        // Test always tries, and clears it when the key works again)
        if purpose != "test" {
            if let Some(reason) = claude_down_now() {
                return Err(AiAccount(reason).into());
            }
        }
        let betas: Vec<String> = request["betas"].as_array().map(|a| a.iter().filter_map(|b| b.as_str().map(str::to_string)).collect()).unwrap_or_default();
        if let Some(o) = request.as_object_mut() {
            o.remove("betas");
            o.remove("stream");
        }
        let mut last_err = anyhow!("no answer");
        for attempt in 0..2 {
            let mut r = self
                .http
                .post(CLAUDE_URL)
                .header("x-api-key", &key)
                .header("anthropic-version", "2023-06-01")
                .timeout(timeout)
                .json(&request);
            if !betas.is_empty() {
                r = r.header("anthropic-beta", betas.join(","));
            }
            let res = match r.send().await {
                Ok(res) => res,
                Err(e) if e.is_timeout() => {
                    last_err = anyhow!("Claude: no answer in {} s", timeout.as_secs());
                    break;
                }
                Err(e) => {
                    last_err = anyhow!("Claude did not answer: {e}");
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    continue;
                }
            };
            let status = res.status();
            let v: Value = res.json().await.unwrap_or(Value::Null);
            let account = account_problem(status.as_u16(), &v);
            if matches!(status.as_u16(), 429 | 500..=599) && attempt == 0 && account.is_none() {
                last_err = anyhow!("Claude: HTTP {status}");
                tokio::time::sleep(Duration::from_secs(3)).await;
                continue;
            }
            // counted whatever the outcome: a bad request costs nothing, an answer does
            let usage = &v["usage"];
            self.run_claude.fetch_add(1, Ordering::Relaxed);
            self.report(json!({
                "run_id": run_id, "kind": "claude", "purpose": purpose, "model": request["model"],
                "input_tokens": usage["input_tokens"].as_u64().unwrap_or(0) + usage["cache_creation_input_tokens"].as_u64().unwrap_or(0),
                "output_tokens": usage["output_tokens"].as_u64().unwrap_or(0),
                "cache_read_input_tokens": usage["cache_read_input_tokens"].as_u64().unwrap_or(0),
                "status": status.as_u16(),
            }));
            if let Some(reason) = account {
                set_claude_down(&reason);
                let detail = v["error"]["message"].as_str().unwrap_or("").to_string();
                return Err(anyhow::Error::new(AiAccount(reason)).context(format!("Claude: HTTP {status}: {detail}")));
            }
            if !status.is_success() {
                return Err(anyhow!("Claude: HTTP {status}: {}", v["error"]["message"].as_str().unwrap_or(&v.to_string())));
            }
            clear_claude_down();
            return Ok((v, "direct"));
        }
        Err(last_err)
    }

    /// One tiny call per key, for Settings' Test button.
    pub async fn test(&self, kind: &str) -> Result<String> {
        match kind {
            "jev" => {
                if !self.direct_jev() {
                    return Err(anyhow!("no Jev key saved"));
                }
                let (a, _) = self
                    .jev(json!({ "purpose": "test", "state": { "text": "Hello there!" },
                        "questions": { "greeting": { "type": "noul", "instructions": "Is `text` a greeting?", "criteria": { "true": "A greeting.", "false": "Anything else." } } } }))
                    .await?;
                Ok(format!("Jev answered (greeting {:.2})", a["greeting"]["noul"].as_f64().unwrap_or(-1.0)))
            }
            _ => {
                if !self.direct_claude() {
                    return Err(anyhow!("no Anthropic key saved"));
                }
                let (v, _) = self
                    .claude(None, "test", json!({ "max_tokens": 16, "messages": [{ "role": "user", "content": "Reply with the word ok." }] }), Duration::from_secs(30))
                    .await?;
                let text = v["content"].as_array().and_then(|c| c.iter().find(|b| b["type"] == "text")).and_then(|b| b["text"].as_str()).unwrap_or("").trim().to_string();
                Ok(format!("{} answered: {text}", v["model"].as_str().unwrap_or("Claude")))
            }
        }
    }
}

fn set_caps(caps: &Mutex<Option<Caps>>, v: &Value) {
    *caps.lock().unwrap() = Some(Caps {
        jev_calls: v["jev_calls"].as_u64().unwrap_or(0),
        jev_daily: v["jev_daily_calls"].as_u64().unwrap_or(u64::MAX),
        claude_usd: v["claude_usd"].as_f64().unwrap_or(0.0),
        claude_daily: v["claude_daily_usd"].as_f64().unwrap_or(f64::MAX),
        jev_run: v["jev_run_calls"].as_u64().unwrap_or(300) as u32,
        claude_run: v["claude_run_calls"].as_u64().unwrap_or(20) as u32,
    });
}

/// Marks the system prompt for prompt caching. Every call kind (look, rate, namer,
/// group, final pick) sends a fixed system prompt and schema, then new images: only
/// that prefix repeats, so the breakpoint goes on the system block (top-level auto
/// caching would put it on the new image: a 1.25x write every call, never read).
/// Under the model's minimum (512 tokens on the 5.5 models) it is simply not cached.
fn cache_system(request: &mut Value) {
    if let Some(text) = request["system"].as_str().map(str::to_string) {
        request["system"] = json!([{"type": "text", "text": text, "cache_control": {"type": "ephemeral"}}]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_system_prompt_is_cached() {
        let mut r = json!({"system": "rules", "messages": []});
        cache_system(&mut r);
        assert_eq!(r["system"][0]["text"], "rules");
        assert_eq!(r["system"][0]["cache_control"]["type"], "ephemeral");
        // already blocks, or none: left alone
        let mut b = json!({"system": [{"type": "text", "text": "x"}]});
        cache_system(&mut b);
        assert!(b["system"][0].get("cache_control").is_none());
        let mut n = json!({"messages": []});
        cache_system(&mut n);
        assert!(n.get("system").map_or(true, Value::is_null));
    }

    fn client(keys: Keys) -> AiClient {
        AiClient::new(Api::new("http://localhost", "x").unwrap(), keys)
    }

    #[test]
    fn direct_only_with_a_key() {
        let c = client(Keys::default());
        assert!(!c.direct_jev() && !c.direct_claude());
        let c = client(Keys { jev: Some("j".into()), anthropic: Some(String::new()), model: None });
        assert!(c.direct_jev() && !c.direct_claude());
        assert_eq!(c.model(), DEFAULT_CLAUDE_MODEL);
        assert!(!format!("{:?}", Keys { jev: Some("secret".into()), ..Default::default() }).contains("secret"));
    }

    #[test]
    fn caps_hold_for_direct_calls() {
        let c = client(Keys { jev: Some("j".into()), anthropic: Some("a".into()), model: None });
        c.set_caps(&json!({ "jev_calls": 0, "jev_daily_calls": 100, "claude_usd": 9.99, "claude_daily_usd": 10.0, "jev_run_calls": 2, "claude_run_calls": 5 }));
        assert!(c.check_cap(true).is_ok());
        c.run_jev.store(2, Ordering::Relaxed);
        assert!(c.check_cap(true).unwrap_err().downcast_ref::<AiCapped>().is_some());
        assert!(c.check_cap(false).is_ok());
        c.set_caps(&json!({ "claude_usd": 10.0, "claude_daily_usd": 10.0 }));
        assert!(c.check_cap(false).is_err());
    }

    #[test]
    fn account_errors_are_told_apart_from_passing_ones() {
        use super::account_problem;
        let e = |t: &str, m: &str| json!({ "type": "error", "error": { "type": t, "message": m } });
        assert!(account_problem(400, &e("invalid_request_error", "Your credit balance is too low to access the Anthropic API.")).unwrap().contains("credit"));
        assert!(account_problem(400, &e("invalid_request_error", "You have reached your specified workspace API spend limit.")).is_some());
        assert!(account_problem(401, &e("authentication_error", "invalid x-api-key")).is_some());
        assert!(account_problem(402, &e("billing_error", "")).is_some());
        let cap = json!({ "error": { "type": "rate_limit_error", "message": "You have reached your API usage limits", "details": { "error_code": "enforced_spend_limit_reached" } } });
        assert!(account_problem(429, &cap).unwrap().contains("monthly"));
        // passing: a rate limit, an overload, a bad request of ours
        assert_eq!(account_problem(429, &e("rate_limit_error", "Number of request tokens has exceeded your per-minute rate limit")), None);
        assert_eq!(account_problem(529, &e("overloaded_error", "Overloaded")), None);
        assert_eq!(account_problem(400, &e("invalid_request_error", "messages: field required")), None);
    }

    /// Live: a made-up key gets a 401 from Anthropic, which turns Claude off for the
    /// app; the next call is refused here without a request. `cargo test -- --ignored`.
    #[tokio::test]
    #[ignore]
    async fn a_refused_key_turns_claude_off_for_the_app() {
        let c = client(Keys { anthropic: Some("sk-ant-api03-not-a-real-key".into()), ..Default::default() });
        let req = || json!({ "max_tokens": 8, "messages": [{ "role": "user", "content": "ok" }] });
        let e = c.claude(None, "look", req(), Duration::from_secs(30)).await.unwrap_err();
        assert!(e.downcast_ref::<AiAccount>().is_some(), "{e:#}");
        assert!(claude_down().unwrap().contains("refused"));
        let t = Instant::now();
        let e = c.claude(None, "look", req(), Duration::from_secs(30)).await.unwrap_err();
        assert!(e.downcast_ref::<AiAccount>().is_some() && t.elapsed() < Duration::from_millis(50), "{e:#}");
        println!("{e:#}");
    }
}
