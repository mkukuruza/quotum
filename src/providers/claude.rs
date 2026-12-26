//! Claude Code: Anthropic's OAuth usage endpoint with the CLI's own token.
//!
//! Only the CLI refreshes that token, so a lapsed one reads "Limits paused"
//! and the last numbers stay until Claude Code runs again.

use super::{
    Account, Ctx, Failure, FetchResult, Fetched, Provider, http_failure, transport_failure,
};
use crate::accounts;
use crate::creds;
use crate::model::{EntryStatus, LimitTick, LimitWindow};
use crate::time::reset_text;
use serde_json::Value;
use std::path::Path;

const HOST: &str = "api.anthropic.com";
const URL: &str = "https://api.anthropic.com/api/oauth/usage";

pub(crate) struct Claude;

fn default_home() -> std::path::PathBuf {
    creds::env_nonempty("CLAUDE_CONFIG_DIR")
        .map_or_else(|| creds::home().join(".claude"), std::path::PathBuf::from)
}

struct Login {
    token: String,
    expired: bool,
    plan: String,
}

fn profile(home: &Path) -> Option<Value> {
    let legacy = home.join(".config.json");
    let path = if legacy.exists() {
        legacy
    } else if home == creds::home().join(".claude") {
        creds::home().join(".claude.json")
    } else {
        home.join(".claude.json")
    };
    creds::read_json(&path)
}

fn plan_name(subscription: &str, tier: &str) -> String {
    let lower = tier.to_ascii_lowercase();
    if let Some((_, after)) = lower.split_once("max_") {
        let multiplier: String = after
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric())
            .collect();
        if multiplier.ends_with('x') {
            return format!("Max {multiplier}");
        }
    }
    let mut chars = subscription.chars();
    chars
        .next()
        .map(|c| c.to_uppercase().collect::<String>() + chars.as_str())
        .unwrap_or_default()
}

fn login(home: &Path, now_ms: i64) -> Option<Login> {
    let doc = creds::read_json(&home.join(".credentials.json"))?;
    let oauth = doc.get("claudeAiOauth")?;
    let token = oauth.get("accessToken")?.as_str()?.trim().to_string();
    if token.is_empty() {
        return None;
    }
    let expires = oauth.get("expiresAt").and_then(Value::as_i64).unwrap_or(0);
    let account = profile(home);
    let tier = account
        .as_ref()
        .and_then(|p| p.get("oauthAccount"))
        .and_then(|a| {
            ["userRateLimitTier", "organizationRateLimitTier"]
                .iter()
                .find_map(|k| a.get(*k).and_then(Value::as_str).filter(|t| !t.is_empty()))
        })
        .or_else(|| oauth.get("rateLimitTier").and_then(Value::as_str))
        .unwrap_or_default();
    let subscription = oauth
        .get("subscriptionType")
        .and_then(Value::as_str)
        .unwrap_or_default();
    Some(Login {
        token,
        expired: expires > 0 && expires <= now_ms,
        plan: plan_name(subscription, tier),
    })
}

fn percent(value: Option<&Value>) -> Option<f64> {
    let n = value?.as_f64().filter(|n| n.is_finite() && *n >= 0.0)?;
    Some((n / 100.0).min(1.0))
}

fn scoped_span(kind: &str) -> &'static str {
    let k = kind.to_ascii_lowercase();
    if k.contains("month") {
        "Monthly"
    } else if k.contains("week") || k.contains("day") {
        "Weekly"
    } else if k.contains("hour") || k.contains("session") {
        "Session"
    } else {
        ""
    }
}

pub(crate) fn parse_usage(root: &Value) -> Vec<LimitWindow> {
    let flat = |key: &str, label: &str| -> Option<LimitWindow> {
        let b = root.get(key).filter(|b| b.is_object())?;
        Some(LimitWindow::new(
            label,
            percent(b.get("utilization"))?,
            reset_text(b.get("resets_at")),
        ))
    };
    let mut rows: Vec<LimitWindow> = [
        ("five_hour", "Session (5-hour)"),
        ("seven_day", "Weekly (7-day)"),
    ]
    .iter()
    .filter_map(|(k, l)| flat(k, l))
    .collect();
    // Model-scoped allowances live only in `limits`; they share the clock of
    // the matching flat window and ride on it as ticks.
    for entry in root
        .get("limits")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let model = entry.pointer("/scope/model");
        let name = model
            .and_then(|m| m.get("display_name").or_else(|| m.get("id")))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        let kind = entry
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let (Some(p), false) = (percent(entry.get("percent")), name.is_empty()) else {
            continue;
        };
        let span = scoped_span(kind);
        let host = match span {
            "Weekly" => "Weekly (7-day)",
            "Session" => "Session (5-hour)",
            _ => "",
        };
        let tick = LimitTick {
            label: crate::model::sanitize_display(name, 32),
            percent: p,
        };
        match rows.iter_mut().find(|r| r.label == host) {
            Some(row) => row.ticks.push(tick),
            None => rows.push(LimitWindow::new(
                format!("{name} {span}").trim(),
                p,
                reset_text(entry.get("resets_at")),
            )),
        }
    }
    rows
}

impl Provider for Claude {
    fn id(&self) -> String {
        "claude".into()
    }
    fn name(&self) -> String {
        "Claude".into()
    }
    fn accounts(&self) -> Vec<Account> {
        let mut list = accounts::accounts_for("claude", default_home());
        if accounts::load("claude").is_none() {
            list.retain(|a| {
                a.home
                    .as_deref()
                    .is_some_and(|h| h.join(".credentials.json").is_file())
            });
        }
        list
    }
    fn switchable(&self) -> bool {
        true
    }

    fn fetch(&self, ctx: &Ctx, account: &Account) -> FetchResult {
        let home = account.home.clone().unwrap_or_else(default_home);
        let Some(login) = login(&home, ctx.now_ms) else {
            return Err(Failure::auth("Sign in with `claude`."));
        };
        if login.expired {
            return Err(Failure::new(
                EntryStatus::Paused,
                "Limits paused",
                "The Claude login lapsed. Run Claude Code once to renew it.",
            ));
        }
        let bearer = format!("Bearer {}", login.token);
        let resp = ctx
            .http
            .get(
                URL,
                &[HOST],
                &[
                    ("Authorization", &bearer),
                    ("anthropic-beta", "oauth-2025-04-20"),
                    ("Accept", "application/json"),
                ],
            )
            .map_err(|e| {
                if e.is_transport() {
                    transport_failure("Anthropic")
                } else {
                    Failure::unavailable("Anthropic", &e.to_string())
                }
            })?;
        if !(200..300).contains(&resp.status) {
            return Err(http_failure("Anthropic", resp.status));
        }
        let limits = resp.json.as_ref().map(parse_usage).unwrap_or_default();
        if limits.is_empty() {
            return Err(Failure::unavailable(
                "Anthropic",
                "Anthropic returned no limits.",
            ));
        }
        Ok(Fetched {
            plan: login.plan,
            limits,
            ..Fetched::default()
        })
    }
}
