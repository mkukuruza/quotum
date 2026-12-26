//! Ollama Cloud: session/weekly/monthly allowances from ollama.com/api/balance
//! or from the local Ollama daemon when `~/.ollama` exists.

use super::{
    Account, Ctx, Failure, FetchResult, Fetched, Provider, finite_number, http_failure,
    transport_failure,
};
use crate::creds;
use crate::model::{Balance, LimitWindow, clamp01};
use crate::time::reset_text;
use serde_json::Value;

const HOST: &str = "ollama.com";
const BALANCE_URL: &str = "https://ollama.com/api/balance";
const ME_URL: &str = "https://ollama.com/api/me";
const DEFAULT_DAEMON: &str = "http://127.0.0.1:11434";
const PI_IDS: &[&str] = &["ollama-cloud", "ollama"];

pub(crate) struct Ollama;

fn config_api_key() -> Option<String> {
    let doc = creds::read_json(&creds::config_home().join("omarchy/agents/ollama.json"))?;
    ["apiKey", "key", "api_key"]
        .iter()
        .find_map(|k| doc.get(*k).and_then(Value::as_str))
        .and_then(creds::resolve_secret)
}

fn api_key() -> Option<String> {
    creds::env_nonempty("OLLAMA_API_KEY")
        .or_else(config_api_key)
        .or_else(|| {
            let doc = creds::pi_auth_json()?;
            PI_IDS
                .iter()
                .find_map(|id| doc.get(*id).and_then(creds::api_key_in_entry))
        })
        .or_else(|| creds::pi_model_keys(PI_IDS, HOST).into_iter().next())
}

fn has_api_key() -> bool {
    creds::env_nonempty("OLLAMA_API_KEY").is_some()
        || config_api_key().is_some()
        || creds::pi_auth_json().is_some_and(|doc| {
            PI_IDS
                .iter()
                .any(|id| doc.get(*id).is_some_and(creds::has_api_key_in_entry))
        })
        || creds::has_pi_model_keys(PI_IDS, HOST)
}

fn daemon_base() -> String {
    let Some(raw) = creds::env_nonempty("OLLAMA_HOST") else {
        return DEFAULT_DAEMON.into();
    };
    let trimmed = raw.trim_end_matches('/');
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_string()
    } else {
        format!("http://{trimmed}")
    }
}

pub(crate) fn parse_balance(payload: &Value) -> (Vec<LimitWindow>, Option<Balance>) {
    let mut limits = Vec::new();
    if let Some(included) = payload.get("included").and_then(Value::as_object) {
        for (key, label) in [
            ("session", "Session (5-hour)"),
            ("weekly", "Weekly (7-day)"),
        ] {
            let Some(window) = included.get(key) else {
                continue;
            };
            if let Some(rem) = finite_number(window.get("remaining_percent")).filter(|v| *v >= 0.0)
            {
                limits.push(LimitWindow::new(
                    label,
                    clamp01(1.0 - rem / 100.0),
                    reset_text(window.get("resets_at")),
                ));
            }
        }
        if let (Some(balance), Some(allowance)) = (
            finite_number(included.get("balance_usd")),
            finite_number(included.get("allowance_usd")).filter(|v| *v > 0.0),
        ) {
            let spent = (allowance - balance).max(0.0);
            let mut win = LimitWindow::new(
                "Monthly",
                clamp01(spent / allowance),
                reset_text(included.get("period").and_then(|p| p.get("until"))),
            );
            win.used_label = format!("${spent:.2} / ${allowance:.2}");
            limits.push(win);
        }
    }
    let balance = finite_number(payload.pointer("/purchased/balance_usd"))
        .filter(|v| *v > 0.0)
        .map(|remaining| Balance {
            remaining,
            funded: 0.0,
            currency: "USD".into(),
        });
    (limits, balance)
}

fn parse_plan(payload: &Value) -> String {
    let raw = payload
        .get("plan")
        .or_else(|| payload.get("Plan"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    let mut chars = raw.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

impl Provider for Ollama {
    fn id(&self) -> String {
        "ollama".into()
    }
    fn name(&self) -> String {
        "Ollama Cloud".into()
    }
    fn can_launch(&self) -> bool {
        false
    }
    fn accounts(&self) -> Vec<Account> {
        let active = has_api_key() || creds::home().join(".ollama").is_dir();
        active.then(Account::single).into_iter().collect()
    }
    fn fetch(&self, ctx: &Ctx, _account: &Account) -> FetchResult {
        let key = api_key();
        let answer = if let Some(ref k) = key {
            let bearer = format!("Bearer {k}");
            ctx.http.get(
                BALANCE_URL,
                &[HOST],
                &[("Authorization", &bearer), ("Accept", "application/json")],
            )
        } else {
            let url = format!("{}/api/balance", daemon_base());
            ctx.http
                .get_loopback(&url, &[("Accept", "application/json")])
        }
        .map_err(|e| {
            if e.is_transport() {
                transport_failure("Ollama Cloud")
            } else {
                Failure::unavailable("Ollama Cloud", &e.to_string())
            }
        })?;
        let body = match (answer.status, answer.json) {
            (200..=299, Some(json)) => json,
            (200..=299, None) => {
                return Err(Failure::unavailable(
                    "Ollama Cloud",
                    "The balance response was not JSON.",
                ));
            }
            (401 | 403, _) if key.is_none() => {
                return Err(Failure::auth("Run `ollama signin` or set OLLAMA_API_KEY."));
            }
            (404, _) if key.is_none() => {
                return Err(Failure::unavailable(
                    "Ollama Cloud",
                    "Local Ollama daemon is too old for balance checks; set OLLAMA_API_KEY.",
                )
                .cooldown(3600));
            }
            (status, _) => return Err(http_failure("Ollama Cloud", status)),
        };
        let (limits, balance) = parse_balance(&body);
        if limits.is_empty() && balance.is_none() {
            return Err(Failure::unavailable(
                "Ollama Cloud",
                "Ollama returned no quota limits.",
            ));
        }
        // Best-effort plan lookup.
        let plan_resp = if let Some(ref k) = key {
            let bearer = format!("Bearer {k}");
            ctx.http
                .post_json(
                    ME_URL,
                    &[HOST],
                    &[("Authorization", &bearer), ("Accept", "application/json")],
                    b"{}",
                )
                .ok()
        } else {
            let url = format!("{}/api/me", daemon_base());
            ctx.http
                .post_loopback_json(&url, &[("Accept", "application/json")], b"{}")
                .ok()
        };
        let plan = plan_resp
            .filter(|r| (200..=299).contains(&r.status))
            .and_then(|r| r.json)
            .map(|j| parse_plan(&j))
            .unwrap_or_default();
        Ok(Fetched {
            plan,
            limits,
            balance,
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
    fn parse_balance_reads_legacy_current_and_purchased() {
        let legacy = json!({
            "included": {
                "session": { "remaining_percent": 75.0, "resets_at": "2026-12-27T04:00:00Z" },
                "weekly": { "remaining_percent": 20.0, "resets_at": "2027-01-01T00:00:00Z" }
            },
            "purchased": { "balance_usd": 12.5 }
        });
        let (limits, bal) = parse_balance(&legacy);
        assert_eq!(limits.len(), 2);
        assert!((limits[0].percent - 0.25).abs() < 1e-6);
        assert!((limits[1].percent - 0.80).abs() < 1e-6);
        assert_eq!(bal.unwrap().remaining, 12.5);

        let current = json!({
            "included": {
                "balance_usd": 14.0,
                "allowance_usd": 20.0,
                "period": { "until": "2027-01-01T00:00:00Z" }
            },
            "purchased": { "balance_usd": 0.0 }
        });
        let (limits, bal) = parse_balance(&current);
        assert_eq!(limits.len(), 1);
        assert_eq!(limits[0].label, "Monthly");
        assert!((limits[0].percent - 0.3).abs() < 1e-6);
        assert_eq!(limits[0].used_label, "$6.00 / $20.00");
        assert!(bal.is_none());
    }
}
