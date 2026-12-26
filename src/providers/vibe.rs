//! Mistral Vibe: monthly Vibe Code and API allowances via Mistral's billing API.

use super::{
    Account, Ctx, Failure, FetchResult, Fetched, Provider, finite_number, http_failure,
    transport_failure,
};
use crate::creds;
use crate::model::{Balance, LimitWindow, clamp01};
use crate::time::reset_text;
use serde_json::Value;
use std::path::{Path, PathBuf};

const HOST: &str = "api.mistral.ai";
const BUDGET_URL: &str = "https://api.mistral.ai/v1/billing/budget";
const PI_IDS: &[&str] = &["mistral"];

pub(crate) struct Vibe;

fn vibe_home() -> PathBuf {
    creds::env_nonempty("VIBE_HOME").map_or_else(|| creds::home().join(".vibe"), PathBuf::from)
}

pub(crate) fn dotenv_value(raw: &str) -> String {
    let v = raw.trim();
    if let Some(q) = v.chars().next().filter(|c| *c == '"' || *c == '\'')
        && let Some(end) = v[1..].find(q)
    {
        return v[1..=end].to_string();
    }
    if let Some(idx) = v.find(" #") {
        return v[..idx].trim().to_string();
    }
    v.to_string()
}

fn env_file_key(home: &Path) -> Option<String> {
    let bytes = crate::fs_safe::read_regular_bounded(&home.join(".env"), 64 * 1024).ok()?;
    let text = std::str::from_utf8(&bytes).ok()?;
    for line in text.lines() {
        let stripped = line.trim().strip_prefix("export ").unwrap_or(line.trim());
        if let Some((name, val)) = stripped.split_once('=')
            && name.trim() == "MISTRAL_API_KEY"
        {
            let value = dotenv_value(val);
            if !value.is_empty() {
                return Some(value);
            }
        }
    }
    None
}

fn api_key() -> Option<String> {
    creds::env_nonempty("MISTRAL_API_KEY")
        .or_else(|| env_file_key(&vibe_home()))
        .or_else(|| {
            let doc = creds::pi_auth_json()?;
            PI_IDS
                .iter()
                .find_map(|id| doc.get(*id).and_then(creds::api_key_in_entry))
        })
        .or_else(|| creds::pi_model_keys(PI_IDS, HOST).into_iter().next())
}

fn has_key() -> bool {
    creds::env_nonempty("MISTRAL_API_KEY").is_some()
        || env_file_key(&vibe_home()).is_some()
        || creds::pi_auth_json().is_some_and(|doc| {
            PI_IDS
                .iter()
                .any(|id| doc.get(*id).is_some_and(creds::has_api_key_in_entry))
        })
        || creds::has_pi_model_keys(PI_IDS, HOST)
}

fn cached_plan() -> String {
    let Some(doc) = creds::read_json(&vibe_home().join("whoami_cache.json")) else {
        return String::new();
    };
    ["plan", "plan_name", "tier"]
        .iter()
        .find_map(|k| {
            doc.get(*k)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_default()
        .to_string()
}

fn allowance(label: &str, detail: Option<&Value>) -> Option<LimitWindow> {
    let detail = detail?.as_object()?;
    let pct = finite_number(detail.get("usage_percentage")).filter(|v| *v >= 0.0)?;
    let _budget = finite_number(detail.get("initial_budget")).filter(|v| *v > 0.0)?;
    let reset = reset_text(detail.get("reset_at"));
    Some(LimitWindow::new(label, clamp01(pct / 100.0), reset))
}

fn vibe_balance(detail: Option<&Value>, vibe_window: Option<&LimitWindow>) -> Option<Balance> {
    let window = vibe_window?;
    let detail = detail?.as_object()?;
    let funded = finite_number(detail.get("initial_budget")).filter(|v| *v > 0.0)?;
    let currency = detail.get("currency").and_then(Value::as_str)?.trim();
    if currency.len() != 3 || !currency.bytes().all(|b| b.is_ascii_uppercase()) {
        return None;
    }
    let spent = (funded * window.percent * 100.0).round() / 100.0;
    Some(Balance {
        remaining: (funded - spent).max(0.0),
        funded,
        currency: currency.to_string(),
    })
}

pub(crate) fn parse_budget(body: &Value) -> Option<(Vec<LimitWindow>, Option<Balance>)> {
    if !body.is_object() || (body.get("vibe_budget").is_none() && body.get("api_budget").is_none())
    {
        return None;
    }
    let vibe_win = allowance("Vibe monthly", body.get("vibe_budget"));
    let balance = vibe_balance(body.get("vibe_budget"), vibe_win.as_ref());
    let mut limits = Vec::new();
    if let Some(w) = vibe_win {
        limits.push(w);
    }
    if let Some(w) = allowance("API monthly", body.get("api_budget")) {
        limits.push(w);
    }
    Some((limits, balance))
}

impl Provider for Vibe {
    fn id(&self) -> String {
        "vibe".into()
    }
    fn name(&self) -> String {
        "Mistral Vibe".into()
    }
    fn accounts(&self) -> Vec<Account> {
        has_key().then(Account::single).into_iter().collect()
    }
    fn fetch(&self, ctx: &Ctx, _account: &Account) -> FetchResult {
        let Some(key) = api_key() else {
            return Err(Failure::auth("Set MISTRAL_API_KEY or run `vibe --setup`."));
        };
        let bearer = format!("Bearer {key}");
        let answer = ctx
            .http
            .get(
                BUDGET_URL,
                &[HOST],
                &[("Authorization", &bearer), ("Accept", "application/json")],
            )
            .map_err(|e| {
                if e.is_transport() {
                    transport_failure("Mistral Vibe")
                } else {
                    Failure::unavailable("Mistral Vibe", &e.to_string())
                }
            })?;
        match (answer.status, answer.json) {
            (200..=299, Some(json)) => {
                let (limits, balance) = parse_budget(&json).ok_or_else(|| {
                    Failure::unavailable(
                        "Mistral Vibe",
                        "Mistral's billing response had an unexpected shape.",
                    )
                })?;
                if limits.is_empty() && balance.is_none() {
                    return Err(Failure::unavailable(
                        "Mistral Vibe",
                        "No monthly allowance on this key.",
                    )
                    .cooldown(3600));
                }
                Ok(Fetched {
                    plan: cached_plan(),
                    limits,
                    balance,
                    ..Fetched::default()
                })
            }
            (200..=299, None) => Err(Failure::unavailable(
                "Mistral Vibe",
                "The billing response was not JSON.",
            )),
            (403 | 404, _) => Err(Failure::unavailable(
                "Mistral Vibe",
                "No monthly allowance on this key.",
            )
            .cooldown(3600)),
            (status, _) => Err(http_failure("Mistral Vibe", status)),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn dotenv_strips_quotes_and_inline_comments() {
        assert_eq!(dotenv_value("\"sk-123\" # comment"), "sk-123");
        assert_eq!(dotenv_value("'sk-456'"), "sk-456");
        assert_eq!(dotenv_value("sk-789 # trailing"), "sk-789");
    }

    #[test]
    fn parse_budget_reads_vibe_and_api_allowances() {
        let payload = json!({
            "vibe_budget": {
                "usage_percentage": 40.0,
                "initial_budget": 15.0,
                "currency": "EUR",
                "reset_at": "2027-01-01T00:00:00Z"
            },
            "api_budget": {
                "usage_percentage": 120.0,
                "initial_budget": 5.0,
                "currency": "EUR",
                "reset_at": "2027-01-01T00:00:00Z"
            }
        });
        let (limits, balance) = parse_budget(&payload).unwrap();
        assert_eq!(limits.len(), 2);
        assert_eq!(limits[0].label, "Vibe monthly");
        assert!((limits[0].percent - 0.4).abs() < 1e-6);
        assert_eq!(limits[1].percent, 1.0);
        let bal = balance.unwrap();
        assert_eq!(bal.currency, "EUR");
        assert!((bal.remaining - 9.0).abs() < 1e-6);
    }
}
