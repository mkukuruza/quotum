//! OpenAI Codex: limits from the Codex CLI's own app-server.
//!
//! One short-lived `codex app-server` per account, started in that account's
//! `CODEX_HOME`, so it answers for that login and refreshes its own tokens.
//! The `codex` on PATH may be Omarchy's account wrapper, which would pick
//! the home itself; the real binary is used instead.

use super::{Account, Ctx, Failure, FetchResult, Fetched, Provider};
use crate::accounts;
use crate::creds;
use crate::fs_safe;
use crate::model::{EntryStatus, LimitTick, LimitWindow, clamp01};
use crate::process;
use crate::time::reset_text;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

pub(crate) struct Codex;

fn default_home() -> PathBuf {
    creds::env_nonempty("CODEX_HOME").map_or_else(|| creds::home().join(".codex"), PathBuf::from)
}

fn codex_binary() -> Option<PathBuf> {
    process::find_binary("codex", &["agent-accounts/bin", "mise/shims"])
}

struct AuthInfo {
    email: String,
    api_key_only: bool,
}

fn auth_info(home: &Path) -> Option<AuthInfo> {
    let bytes = fs_safe::read_regular_bounded(&home.join("auth.json"), 256 * 1024).ok()?;
    let doc: Value = serde_json::from_slice(&bytes).ok()?;
    let api_key_only = doc.get("auth_mode").and_then(Value::as_str) == Some("apikey")
        || (doc.get("tokens").is_none_or(Value::is_null)
            && doc
                .get("OPENAI_API_KEY")
                .is_some_and(|k| k.as_str().is_some_and(|s| !s.is_empty())));
    let email = doc
        .pointer("/tokens/id_token")
        .and_then(Value::as_str)
        .and_then(|t| URL_SAFE_NO_PAD.decode(t.split('.').nth(1)?).ok())
        .and_then(|p| serde_json::from_slice::<Value>(&p).ok())
        .and_then(|c| c.get("email").and_then(Value::as_str).map(str::to_string))
        .unwrap_or_default();
    Some(AuthInfo {
        email,
        api_key_only,
    })
}

fn plan_name(wire: &str) -> String {
    match wire {
        "pro" => "Pro 200".into(),
        "promax" => "Pro 500".into(),
        "team" => "Business".into(),
        "" => String::new(),
        other => {
            let mut c = other.chars();
            c.next()
                .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
                .unwrap_or_default()
        }
    }
}

fn span_label(minutes: i64) -> String {
    match minutes {
        m if m >= 28 * 24 * 60 => "Monthly".into(),
        10_080 => "Weekly (7-day)".into(),
        300 => "Session (5-hour)".into(),
        m if m > 0 && m % 60 == 0 => format!("{}-hour", m / 60),
        m if m > 0 => format!("{m}-minute"),
        _ => "Limit".into(),
    }
}

fn window(node: Option<&Value>) -> Option<(i64, f64, String)> {
    let node = node?.as_object()?;
    let used = node
        .get("usedPercent")?
        .as_f64()
        .filter(|u| u.is_finite())?;
    let minutes = node
        .get("windowDurationMins")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let reset = reset_text(node.get("resetsAt"));
    Some((minutes, clamp01(used / 100.0), reset))
}

/// The general bucket's windows are rows; a model's own bucket becomes a
/// tick on the window of the same span.
pub(crate) fn parse_rate_limits(result: &Value) -> (Vec<LimitWindow>, String) {
    let mut buckets: Vec<(String, &Value)> = result
        .get("rateLimitsByLimitId")
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .filter(|(_, v)| v.is_object())
                .map(|(k, v)| (k.clone(), v))
                .collect()
        })
        .unwrap_or_default();
    if buckets.is_empty()
        && let Some(legacy) = result.get("rateLimits").filter(|v| v.is_object())
    {
        buckets.push(("codex".into(), legacy));
    }
    buckets.sort_by_key(|(id, _)| id != "codex");
    let plan = buckets
        .iter()
        .find_map(|(_, b)| {
            b.get("planType")
                .and_then(Value::as_str)
                .filter(|p| !p.is_empty())
        })
        .unwrap_or_default()
        .to_string();
    let single = buckets.len() == 1;
    let mut rows: Vec<LimitWindow> = Vec::new();
    for (id, bucket) in &buckets {
        let name = bucket
            .get("limitName")
            .and_then(Value::as_str)
            .unwrap_or(id)
            .trim();
        let general = id == "codex" || (single && bucket.get("limitName").is_none());
        for slot in ["primary", "secondary"] {
            let Some((minutes, percent, reset)) = window(bucket.get(slot)) else {
                continue;
            };
            let label = span_label(minutes);
            if general {
                rows.push(LimitWindow::new(&label, percent, reset));
            } else if let Some(row) = rows.iter_mut().find(|r| r.label == label) {
                row.ticks.push(LimitTick {
                    label: crate::model::sanitize_display(name, 32),
                    percent,
                });
            } else {
                rows.push(LimitWindow::new(&format!("{name} {label}"), percent, reset));
            }
        }
    }
    let cap = buckets
        .iter()
        .find_map(|(_, b)| b.get("individualLimit").filter(|l| l.is_object()));
    if let Some(cap) = cap {
        let share = match (
            cap.get("limit").and_then(Value::as_f64),
            cap.get("used").and_then(Value::as_f64),
        ) {
            (Some(limit), Some(used)) if limit > 0.0 => Some(used / limit),
            _ => cap
                .get("remainingPercent")
                .and_then(Value::as_f64)
                .map(|r| 1.0 - r / 100.0),
        };
        if let Some(share) = share {
            let reset = reset_text(cap.get("resetsAt"));
            rows.push(LimitWindow::new("Spend limit", share, reset));
        }
    }
    (rows, plan_name(&plan))
}

struct AppServer {
    child: std::process::Child,
    lines: mpsc::Receiver<String>,
}

impl Drop for AppServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

const MAX_LINE_BYTES: usize = 256 * 1024;
const MAX_QUEUED_LINES: usize = 64;

fn start(codex: &Path, home: &Path) -> Option<AppServer> {
    let mut child = Command::new(codex)
        .args(["-s", "read-only", "-a", "on-request", "app-server"])
        .env("CODEX_HOME", home)
        .env_remove("CODEX_ACCESS_TOKEN")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let stdout = child.stdout.take()?;
    let (tx, lines) = mpsc::sync_channel(MAX_QUEUED_LINES);
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        loop {
            let mut buf = Vec::new();
            let read = (&mut reader)
                .take(MAX_LINE_BYTES as u64 + 1)
                .read_until(b'\n', &mut buf);
            match read {
                Ok(0) | Err(_) => break,
                Ok(_) if buf.len() > MAX_LINE_BYTES => {
                    // Discard rest of oversized line instead of buffering it.
                    let mut sink = [0u8; 4096];
                    while !buf.ends_with(b"\n") {
                        match reader.read(&mut sink) {
                            Ok(0) | Err(_) => return,
                            Ok(n) if sink.get(..n).is_some_and(|s| s.contains(&b'\n')) => break,
                            Ok(_) => {}
                        }
                    }
                }
                Ok(_) => {
                    // korsai-ignore[silent-error]: non-UTF-8 lines from the child are skipped while waiting for JSON-RPC
                    let Ok(line) = String::from_utf8(buf) else {
                        continue;
                    };
                    if tx.send(line).is_err() {
                        break;
                    }
                }
            }
        }
    });
    Some(AppServer { child, lines })
}

impl AppServer {
    fn send(&mut self, frame: &Value) -> bool {
        self.child.stdin.as_mut().is_some_and(|stdin| {
            writeln!(stdin, "{frame}")
                .and_then(|()| stdin.flush())
                .is_ok()
        })
    }

    fn request(
        &mut self,
        id: i64,
        method: &str,
        params: &Value,
        timeout: Duration,
    ) -> Option<Value> {
        if !self.send(&json!({"id": id, "method": method, "params": params})) {
            return None;
        }
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.checked_duration_since(Instant::now())?;
            let line = self.lines.recv_timeout(left).ok()?;
            if let Ok(msg) = serde_json::from_str::<Value>(&line)
                && msg.get("id").and_then(Value::as_i64) == Some(id)
            {
                return Some(msg);
            }
        }
    }
}

impl Provider for Codex {
    fn id(&self) -> String {
        "codex".into()
    }
    fn name(&self) -> String {
        "Codex".into()
    }
    fn switchable(&self) -> bool {
        true
    }
    fn accounts(&self) -> Vec<Account> {
        let mut list = accounts::accounts_for("codex", default_home());
        list.retain(|a| {
            a.home
                .as_deref()
                .is_some_and(|h| h.join("auth.json").is_file())
        });
        for a in &mut list {
            if a.email.is_empty() {
                a.email = a
                    .home
                    .as_deref()
                    .and_then(auth_info)
                    .map(|i| i.email)
                    .unwrap_or_default();
            }
        }
        list
    }

    fn fetch(&self, _ctx: &Ctx, account: &Account) -> FetchResult {
        let home = account.home.clone().unwrap_or_else(default_home);
        let Some(info) = auth_info(&home) else {
            return Err(Failure::auth("Sign in with `codex login`."));
        };
        if info.api_key_only {
            return Ok(Fetched {
                email: info.email,
                help_text: "An API-key login has no plan limits to read.".into(),
                ..Fetched::default()
            });
        }
        let Some(codex) = codex_binary() else {
            return Err(Failure::unavailable(
                "Codex",
                "codex was not found on PATH.",
            ));
        };
        let Some(mut server) = start(&codex, &home) else {
            return Err(Failure::unavailable(
                "Codex",
                "Could not start the Codex app-server.",
            ));
        };
        let t = Duration::from_secs(10);
        let init = json!({"clientInfo": {"name": "quotum", "version": env!("CARGO_PKG_VERSION")}});
        if server.request(1, "initialize", &init, t).is_none() {
            return Err(Failure::unavailable(
                "Codex",
                "The Codex app-server did not answer.",
            ));
        }
        server.send(&json!({"method": "initialized", "params": {}}));
        let Some(reply) = server.request(2, "account/rateLimits/read", &json!({}), t) else {
            return Err(Failure::unavailable(
                "Codex",
                "The Codex app-server did not answer.",
            ));
        };
        if let Some(err) = reply.get("error").filter(|e| e.is_object()) {
            let auth = err
                .get("message")
                .and_then(Value::as_str)
                .is_some_and(|m| m.to_ascii_lowercase().contains("auth"));
            return Err(if auth {
                Failure::new(
                    EntryStatus::AuthRequired,
                    "Waiting for sign-in",
                    "Sign in with `codex login`.",
                )
            } else {
                Failure::unavailable("Codex", "The Codex app-server refused the request.")
            });
        }
        let result = reply.get("result").unwrap_or(&Value::Null);
        let (limits, plan) = parse_rate_limits(result);
        if limits.is_empty() {
            return Err(Failure::unavailable(
                "Codex",
                "The Codex app-server answered without rate limits.",
            ));
        }
        Ok(Fetched {
            plan,
            email: info.email,
            limits,
            ..Fetched::default()
        })
    }
}
