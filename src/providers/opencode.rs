//! OpenCode Go: rolling, weekly and monthly meters from the Go gateway.
//!
//! Which sign-in the gateway accepts is not knowable from here, and a
//! machine often holds several (a Zen key without a Go plan, a Console
//! session, a Go key kept by pi). Each is tried in turn; a key with no Go
//! plan is only skipped, and remembered for an hour.

use super::{
    Account, Ctx, Failure, FetchResult, Fetched, Provider, http_failure, transport_failure,
};
use crate::creds;
use crate::model::{EntryStatus, LimitWindow, clamp01};
use crate::process;
use crate::time::{format_rfc3339_utc, now_unix_secs, parse_rfc3339_to_epoch_secs};
use serde_json::Value;
use std::process::Command;
use std::time::Duration;

const HOST: &str = "opencode.ai";
const KEY_URL: &str = "https://opencode.ai/zen/go/v1/usage";
const CONSOLE_URL: &str = "https://opencode.ai/inference/go/v1/usage";

pub(crate) struct OpenCode;

#[derive(Clone)]
pub(crate) struct Candidate {
    pub token: String,
    pub console_org: Option<String>,
}

fn key_in(doc: &Value) -> Option<String> {
    ["opencode-go", "opencode"]
        .iter()
        .filter_map(|id| doc.get(*id))
        .filter(|e| {
            e.get("type")
                .and_then(Value::as_str)
                .is_none_or(|t| matches!(t, "api" | "key" | "zen"))
        })
        .find_map(creds::secret_in_entry)
}

/// Rows of OpenCode V2's credential table, read with the system `sqlite3`
/// in read-only mode; absent `sqlite3` or database simply means no rows.
fn database_candidates() -> Vec<Candidate> {
    let db = creds::data_home().join("opencode/opencode.db");
    if !db.is_file() {
        return Vec::new();
    }
    let mut command = Command::new("sqlite3");
    command.args([
        "-readonly",
        "-json",
        &db.to_string_lossy(),
        "SELECT value FROM credential WHERE active = 1 AND integration_id IN ('opencode-go','opencode') ORDER BY integration_id = 'opencode-go' DESC, time_updated DESC",
    ]);
    let Ok(out) = process::run(&mut command, Duration::from_secs(5)) else {
        return Vec::new();
    };
    // korsai-ignore[silent-error]: sqlite3 prints nothing for an empty table, which is no rows, not an error
    let Ok(rows) = serde_json::from_slice::<Vec<Value>>(&out.stdout) else {
        return Vec::new();
    };
    let now_ms = now_unix_secs() * 1000;
    rows.iter()
        .filter_map(|row| serde_json::from_str::<Value>(row.get("value")?.as_str()?).ok())
        .filter_map(|v| match v.get("type").and_then(Value::as_str)? {
            "key" => Some(Candidate {
                token: creds::resolve_secret(v.get("key")?.as_str()?)?,
                console_org: None,
            }),
            "oauth" => {
                let expired = v
                    .get("expires")
                    .and_then(Value::as_i64)
                    .is_some_and(|e| e > 0 && e <= now_ms);
                let org = v
                    .pointer("/metadata/orgID")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if expired {
                    return None;
                }
                Some(Candidate {
                    token: creds::resolve_secret(v.get("access")?.as_str()?)?,
                    console_org: Some(org.to_string()),
                })
            }
            _ => None,
        })
        .collect()
}

/// Whether any sign-in is named; nothing is resolved or run.
fn has_candidates() -> bool {
    let entry_named = |doc: &Value| {
        ["opencode-go", "opencode"]
            .iter()
            .filter_map(|id| doc.get(*id))
            .any(creds::has_secret_in_entry)
    };
    ["OPENCODE_GO_API_KEY", "OPENCODE_API_KEY"]
        .iter()
        .any(|n| creds::env_nonempty(n).is_some())
        || creds::read_json(&creds::data_home().join("opencode/auth.json"))
            .is_some_and(|d| entry_named(&d))
        || creds::pi_auth_json().is_some_and(|d| entry_named(&d))
        || creds::has_pi_model_keys(&["opencode-go", "opencode", "opencode-go-native"], HOST)
        || creds::data_home().join("opencode/opencode.db").is_file()
}

fn file_candidates() -> Vec<Candidate> {
    let mut keys: Vec<String> = ["OPENCODE_GO_API_KEY", "OPENCODE_API_KEY"]
        .iter()
        .filter_map(|n| creds::env_nonempty(n))
        .collect();
    keys.extend(
        creds::read_json(&creds::data_home().join("opencode/auth.json"))
            .as_ref()
            .and_then(key_in),
    );
    keys.extend(creds::pi_auth_json().as_ref().and_then(key_in));
    keys.extend(creds::pi_model_keys(
        &["opencode-go", "opencode", "opencode-go-native"],
        HOST,
    ));
    let mut out: Vec<Candidate> = Vec::new();
    for token in keys {
        if !out.iter().any(|c| c.token == token) {
            out.push(Candidate {
                token,
                console_org: None,
            });
        }
    }
    out
}

fn window(label: &str, node: Option<&Value>) -> Option<LimitWindow> {
    let node = node?.as_object()?;
    let percent = node
        .get("percent")
        .or_else(|| node.get("usagePercent"))?
        .as_f64()?
        / 100.0;
    let percent = if node.get("status").and_then(Value::as_str) == Some("rate-limited") {
        1.0
    } else {
        percent
    };
    let reset = node
        .get("resetsAt")
        .and_then(Value::as_str)
        .and_then(parse_rfc3339_to_epoch_secs)
        .or_else(|| {
            let secs = node.get("resetInSec")?.as_i64()?;
            (secs > 0).then(|| now_unix_secs() + secs)
        })
        .map(format_rfc3339_utc)
        .unwrap_or_default();
    Some(LimitWindow::new(label, clamp01(percent), reset))
}

pub fn parse_usage(root: &Value) -> Vec<LimitWindow> {
    let usage = root.get("usage").filter(|u| u.is_object()).unwrap_or(root);
    [
        ("rolling", "Rolling (5h)"),
        ("weekly", "Weekly (7-day)"),
        ("monthly", "Monthly"),
    ]
    .iter()
    .filter_map(|(key, label)| {
        window(
            label,
            usage.get(*key).or_else(|| root.get(format!("{key}Usage"))),
        )
    })
    .collect()
}

impl Provider for OpenCode {
    fn id(&self) -> String {
        "opencode".into()
    }
    fn name(&self) -> String {
        "OpenCode Go".into()
    }
    fn accounts(&self) -> Vec<Account> {
        has_candidates().then(Account::single).into_iter().collect()
    }

    fn fetch(&self, ctx: &Ctx, _account: &Account) -> FetchResult {
        let mut no_plan = false;
        let mut refused = false;
        let mut tried: Vec<String> = Vec::new();
        let file_list = file_candidates();
        for batch in [false, true] {
            let list = if batch {
                database_candidates()
            } else {
                file_list.clone()
            };
            for c in list {
                if tried.iter().any(|t| t == &c.token) {
                    continue;
                }
                tried.push(c.token.clone());
                let bearer = format!("Bearer {}", c.token);
                let mut headers = vec![
                    ("Authorization", bearer.as_str()),
                    ("Accept", "application/json"),
                ];
                if let Some(org) = c.console_org.as_deref().filter(|o| !o.is_empty()) {
                    headers.push(("x-opencode-org-id", org));
                }
                let url = if c.console_org.is_some() {
                    CONSOLE_URL
                } else {
                    KEY_URL
                };
                match ctx.http.get(url, &[HOST], &headers) {
                    Ok(r) if (200..300).contains(&r.status) => {
                        let limits = r.json.as_ref().map(parse_usage).unwrap_or_default();
                        if limits.is_empty() {
                            return Err(Failure::unavailable(
                                "OpenCode",
                                "OpenCode returned no quota windows.",
                            ));
                        }
                        return Ok(Fetched {
                            plan: "Go".into(),
                            limits,
                            ..Fetched::default()
                        });
                    }
                    Ok(r) if r.status == 403 => no_plan = true,
                    Ok(r) if r.status == 401 => refused = true,
                    Ok(r) => return Err(http_failure("OpenCode", r.status)),
                    Err(e) if e.is_transport() => return Err(transport_failure("OpenCode")),
                    Err(e) => return Err(Failure::unavailable("OpenCode", &e.to_string())),
                }
            }
        }
        if no_plan {
            return Err(Failure::new(
                EntryStatus::Unavailable,
                "No Go plan",
                "The saved OpenCode sign-ins have no active Go plan (the subscription ended or was never bought).",
            )
            .cooldown(3600));
        }
        if refused {
            return Err(Failure::auth(
                "OpenCode rejected the saved key. Reconnect with /connect.",
            ));
        }
        Err(Failure::auth("No OpenCode sign-in found."))
    }
}
