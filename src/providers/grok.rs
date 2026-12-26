//! Grok: weekly credits and unified monthly quota via cli-chat-proxy.grok.com,
//! with multi-account switching through Omarchy's account registry.

use super::{
    Account, Ctx, Failure, FetchResult, Fetched, Provider, finite_number, http_failure,
    transport_failure,
};
use crate::accounts;
use crate::creds;
use crate::model::{EntryStatus, LimitWindow, clamp01};
use crate::time::{now_unix_secs, parse_epoch_flexible, reset_text};
use serde_json::Value;
use std::path::{Path, PathBuf};

const HOST: &str = "cli-chat-proxy.grok.com";
const CREDITS_URL: &str = "https://cli-chat-proxy.grok.com/v1/billing?format=credits";
const MONTHLY_URL: &str = "https://cli-chat-proxy.grok.com/v1/billing";
const REFRESH_LIFETIME_SECS: i64 = 30 * 24 * 3600;

pub(crate) struct Grok;

fn default_home() -> PathBuf {
    creds::env_nonempty("GROK_HOME").map_or_else(|| creds::home().join(".grok"), PathBuf::from)
}

fn read_login(home: &Path) -> Option<Value> {
    let doc = creds::read_json(&home.join("auth.json"))?;
    doc.as_object()?.values().find(|v| v.is_object()).cloned()
}

fn read_plan(home: &Path) -> String {
    let Some(doc) = creds::read_json(&home.join("settings_cache.json")) else {
        return String::new();
    };
    let Some(raw) = doc.get("payload").and_then(Value::as_str) else {
        return String::new();
    };
    serde_json::from_str::<Value>(raw)
        .ok()
        .and_then(|v| {
            v.pointer("/settings/subscription_tier_display")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_default()
}

/// Protobuf JSON encodes money/numbers either directly or as `{"val": n}`.
fn pb_amount(value: Option<&Value>) -> Option<f64> {
    let v = value?;
    if let Some(obj) = v.as_object() {
        return match obj.get("val") {
            Some(inner) => finite_number(Some(inner)),
            None => Some(0.0),
        };
    }
    finite_number(Some(v))
}

#[derive(Clone, Copy)]
pub(crate) enum CreditsMode {
    SkipUnified,
    IncludeUnified,
}

pub(crate) fn parse_credits(data: &Value, mode: CreditsMode, now_secs: i64) -> Option<LimitWindow> {
    let config = data.get("config")?;
    let period = config.get("currentPeriod")?;
    let end_secs = period.get("end").and_then(parse_epoch_flexible);
    let unified = matches!(mode, CreditsMode::SkipUnified)
        && config.get("isUnifiedBillingUser").and_then(Value::as_bool) == Some(true);
    let used = match pb_amount(config.get("creditUsagePercent")) {
        Some(v) => v,
        None => {
            if unified {
                return None;
            }
            if end_secs.is_some_and(|e| e <= now_secs) {
                return None;
            }
            0.0
        }
    };
    let kind = period
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_ascii_uppercase();
    let label = if kind.contains("WEEK") {
        "Weekly (7-day)"
    } else {
        "Monthly"
    };
    Some(LimitWindow::new(
        label,
        clamp01(used / 100.0),
        reset_text(period.get("end")),
    ))
}

pub(crate) fn parse_monthly(data: &Value) -> Option<LimitWindow> {
    let config = data.get("config")?;
    let quota = pb_amount(config.get("monthlyLimit")).filter(|v| *v > 0.0)?;
    let used = pb_amount(config.get("used")).unwrap_or(0.0).max(0.0);
    Some(LimitWindow::new(
        "Monthly",
        clamp01(used / quota),
        reset_text(config.get("billingPeriodEnd")),
    ))
}

impl Provider for Grok {
    fn id(&self) -> String {
        "grok".into()
    }
    fn name(&self) -> String {
        "Grok".into()
    }
    fn switchable(&self) -> bool {
        true
    }
    fn accounts(&self) -> Vec<Account> {
        accounts::accounts_for("grok", default_home())
    }
    fn fetch(&self, ctx: &Ctx, account: &Account) -> FetchResult {
        let home = account.home.clone().unwrap_or_else(default_home);
        let Some(entry) = read_login(&home) else {
            return Err(Failure::auth("Start Grok or run `grok login`."));
        };
        let Some(token) = entry
            .get("key")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Err(Failure::auth("Start Grok or run `grok login`."));
        };
        let now = now_unix_secs();
        if let Some(exp) = entry.get("expires_at").and_then(parse_epoch_flexible)
            && exp <= now
        {
            let has_refresh = entry
                .get("refresh_token")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
            if has_refresh && now - exp < REFRESH_LIFETIME_SECS {
                return Err(Failure::new(
                    EntryStatus::Paused,
                    "Limits paused",
                    "Grok access token lapsed. Start Grok to refresh it.",
                ));
            }
            return Err(Failure::auth(
                "Grok's saved sign-in expired. Run `grok login`.",
            ));
        }

        let bearer = format!("Bearer {token}");
        let headers = [
            ("Authorization", bearer.as_str()),
            ("Accept", "application/json"),
        ];
        let credits_resp = ctx.http.get(CREDITS_URL, &[HOST], &headers).map_err(|e| {
            if e.is_transport() {
                transport_failure("Grok")
            } else {
                Failure::unavailable("Grok", &e.to_string())
            }
        })?;
        let credits = match (credits_resp.status, credits_resp.json) {
            (200..=299, Some(json)) => json,
            (200..=299, None) => {
                return Err(Failure::unavailable(
                    "Grok",
                    "The billing response was not JSON.",
                ));
            }
            (status, _) => return Err(http_failure("Grok", status)),
        };

        let mut limits = Vec::new();
        let is_unified = credits
            .pointer("/config/isUnifiedBillingUser")
            .and_then(Value::as_bool)
            == Some(true);
        if let Some(weekly) = parse_credits(&credits, CreditsMode::SkipUnified, now) {
            let weekly_label = weekly.label.clone();
            limits.push(weekly);
            if is_unified
                && weekly_label == "Weekly (7-day)"
                && let Ok(r) = ctx.http.get(MONTHLY_URL, &[HOST], &headers)
                && (200..=299).contains(&r.status)
                && let Some(m) = r.json.as_ref().and_then(parse_monthly)
            {
                limits.push(m);
            }
        } else if let Ok(r) = ctx.http.get(MONTHLY_URL, &[HOST], &headers)
            && (200..=299).contains(&r.status)
            && let Some(monthly_json) = r.json
        {
            if let Some(m) = parse_monthly(&monthly_json) {
                limits.push(m);
            } else if let Some(fallback) = parse_credits(&credits, CreditsMode::IncludeUnified, now)
            {
                limits.push(fallback);
            }
        }
        if limits.is_empty() {
            return Err(Failure::unavailable(
                "Grok",
                "Grok's billing endpoint returned no usable quota.",
            ));
        }
        Ok(Fetched {
            plan: read_plan(&home),
            limits,
            ..Fetched::default()
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_protobuf_val_wrappers_and_unified_fallback() {
        let credits = json!({
            "config": {
                "isUnifiedBillingUser": true,
                "currentPeriod": { "type": "PERIOD_TYPE_WEEK", "end": "2027-01-03T00:00:00Z" }
            }
        });
        assert!(parse_credits(&credits, CreditsMode::SkipUnified, 1_798_000_000).is_none());
        let fallback = parse_credits(&credits, CreditsMode::IncludeUnified, 1_798_000_000).unwrap();
        assert_eq!(fallback.label, "Weekly (7-day)");
        assert_eq!(fallback.percent, 0.0);

        let monthly = json!({
            "config": {
                "monthlyLimit": { "val": 200 },
                "used": { "val": 50 },
                "billingPeriodEnd": "2027-01-01T00:00:00Z"
            }
        });
        let win = parse_monthly(&monthly).unwrap();
        assert_eq!(win.label, "Monthly");
        assert!((win.percent - 0.25).abs() < 1e-6);
    }
}
