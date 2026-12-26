//! Cursor: monthly/weekly included usage and on-demand spend limit via
//! Cursor's Connect JSON dashboard endpoint (`api2.cursor.sh`).

use super::{
    Account, Ctx, Failure, FetchResult, Fetched, Provider, finite_number, http_failure,
    transport_failure,
};
use crate::creds;
use crate::model::{EntryStatus, LimitTick, LimitWindow, clamp01};
use crate::time::{now_unix_secs, parse_epoch_flexible, reset_text};
use serde_json::Value;
use std::path::PathBuf;

const HOST: &str = "api2.cursor.sh";
const PERIOD_URL: &str =
    "https://api2.cursor.sh/aiserver.v1.DashboardService/GetCurrentPeriodUsage";
const PLAN_URL: &str = "https://api2.cursor.sh/aiserver.v1.DashboardService/GetPlanInfo";

pub(crate) struct Cursor;

fn auth_path() -> PathBuf {
    creds::env_nonempty("CURSOR_AUTH_PATH").map_or_else(
        || creds::config_home().join("cursor/auth.json"),
        PathBuf::from,
    )
}

fn state_db_path() -> PathBuf {
    creds::config_home().join("Cursor/User/globalStorage/state.vscdb")
}

fn ide_value(key: &str) -> Option<String> {
    let sql = format!("SELECT value FROM ItemTable WHERE key = '{key}' LIMIT 1");
    let rows = creds::sqlite_readonly_query(&state_db_path(), &sql)?;
    let val = rows.first()?.get("value")?;
    val.as_str()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn token_lapsed(token: &str) -> bool {
    let Some(payload) = creds::jwt_payload(token) else {
        return false;
    };
    payload
        .get("exp")
        .and_then(parse_epoch_flexible)
        .is_some_and(|exp| exp <= now_unix_secs())
}

fn token_email(token: &str, from_ide: bool) -> String {
    if let Some(email) = creds::jwt_payload(token)
        .and_then(|p| p.get("email").and_then(Value::as_str).map(str::to_string))
        .filter(|s| !s.trim().is_empty())
    {
        return email;
    }
    if from_ide {
        return ide_value("cursorAuth/cachedEmail").unwrap_or_default();
    }
    String::new()
}

fn resolve_token() -> Option<(String, bool)> {
    if let Some(bearer) = creds::env_nonempty("CURSOR_AUTH_TOKEN") {
        return Some((bearer, false));
    }
    let auth = creds::read_json(&auth_path());
    let traded = auth
        .as_ref()
        .and_then(|d| d.get("accessToken"))
        .and_then(Value::as_str)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if let Some(api_key) = creds::env_nonempty("CURSOR_API_KEY") {
        let matches = auth
            .as_ref()
            .and_then(|d| d.get("apiKey"))
            .and_then(Value::as_str)
            .is_some_and(|k| k.trim() == api_key);
        return matches.then_some(traded).flatten().map(|t| (t, false));
    }
    if let Some(ref cli) = traded
        && !token_lapsed(cli)
    {
        return Some((cli.clone(), false));
    }
    if let Some(ide) = ide_value("cursorAuth/accessToken")
        && (!token_lapsed(&ide) || traded.is_none())
    {
        return Some((ide, true));
    }
    traded.map(|t| (t, false))
}

fn is_weekly(plan_info: Option<&Value>) -> bool {
    let Some(val) = plan_info.and_then(|p| p.get("includedUsagePeriod")) else {
        return false;
    };
    match val {
        Value::Number(n) => n.as_i64() == Some(2),
        Value::String(s) => matches!(
            s.trim().to_ascii_uppercase().as_str(),
            "WEEKLY" | "INCLUDED_USAGE_PERIOD_WEEKLY"
        ),
        _ => false,
    }
}

pub(crate) fn parse_usage(period: &Value, plan_info: Option<&Value>) -> Option<Fetched> {
    let plan_name = plan_info
        .and_then(|p| p.get("planName"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let plan = period.get("planUsage").and_then(Value::as_object);
    let spend = period.get("spendLimitUsage").and_then(Value::as_object);
    let cycle_reset = reset_text(period.get("billingCycleEnd"));
    let weekly = is_weekly(plan_info);
    let included_label = if weekly { "Weekly (7-day)" } else { "Monthly" };
    let included_reset = if weekly {
        reset_text(plan_info.and_then(|p| p.get("includedUsageResetsAt")))
    } else {
        cycle_reset.clone()
    };

    let mut limits = Vec::new();
    if let Some(p) = plan
        && let Some(total) = finite_number(p.get("totalPercentUsed"))
    {
        let mut win = LimitWindow::new(included_label, clamp01(total / 100.0), included_reset);
        for (key, label) in [("autoPercentUsed", "Auto"), ("apiPercentUsed", "Named")] {
            if let Some(pct) = finite_number(p.get(key)) {
                win.ticks.push(LimitTick {
                    label: label.into(),
                    percent: clamp01(pct / 100.0),
                });
            }
        }
        limits.push(win);
    }
    if let Some(s) = spend
        && let Some(limit_cents) = finite_number(s.get("individualLimit")).filter(|v| *v > 0.0)
    {
        let used_cents = finite_number(s.get("individualUsed"))
            .unwrap_or(0.0)
            .max(0.0);
        let mut win = LimitWindow::new(
            "Spend limit",
            clamp01(used_cents / limit_cents),
            cycle_reset,
        );
        win.used_label = format!("${:.2} / ${:.2}", used_cents / 100.0, limit_cents / 100.0);
        limits.push(win);
    }
    (!limits.is_empty()).then_some(Fetched {
        plan: plan_name,
        limits,
        ..Fetched::default()
    })
}

impl Provider for Cursor {
    fn id(&self) -> String {
        "cursor".into()
    }
    fn name(&self) -> String {
        "Cursor".into()
    }
    fn accounts(&self) -> Vec<Account> {
        let active = creds::env_nonempty("CURSOR_AUTH_TOKEN").is_some()
            || creds::env_nonempty("CURSOR_API_KEY").is_some()
            || auth_path().is_file()
            || state_db_path().is_file();
        active.then(Account::single).into_iter().collect()
    }
    fn fetch(&self, ctx: &Ctx, _account: &Account) -> FetchResult {
        let Some((token, from_ide)) = resolve_token() else {
            return Err(Failure::auth(
                "Sign in to Cursor or run `cursor-agent login`.",
            ));
        };
        if token_lapsed(&token) {
            return Err(Failure::new(
                EntryStatus::Paused,
                "Limits paused",
                "Cursor access token lapsed. Open Cursor or run `cursor-agent` to refresh it.",
            ));
        }
        let bearer = format!("Bearer {token}");
        let headers = [
            ("Authorization", bearer.as_str()),
            ("Connect-Protocol-Version", "1"),
            ("x-cursor-client-type", "cli"),
        ];
        let answer = ctx
            .http
            .post_json(PERIOD_URL, &[HOST], &headers, b"{}")
            .map_err(|e| {
                if e.is_transport() {
                    transport_failure("Cursor")
                } else {
                    Failure::unavailable("Cursor", &e.to_string())
                }
            })?;
        let period = match (answer.status, answer.json) {
            (200..=299, Some(json)) => json,
            (200..=299, None) => {
                return Err(Failure::unavailable(
                    "Cursor",
                    "The usage response was not JSON.",
                ));
            }
            (status, _) => return Err(http_failure("Cursor", status)),
        };
        let plan_info = ctx
            .http
            .post_json(PLAN_URL, &[HOST], &headers, b"{}")
            .ok()
            .filter(|r| (200..=299).contains(&r.status))
            .and_then(|r| r.json)
            .and_then(|j| j.get("planInfo").cloned());
        let mut fetched = parse_usage(&period, plan_info.as_ref()).ok_or_else(|| {
            Failure::unavailable("Cursor", "No usage meters in Cursor's response.")
        })?;
        fetched.email = token_email(&token, from_ide);
        Ok(fetched)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parse_usage_maps_weekly_ticks_and_spend_limit() {
        let period = json!({
            "billingCycleEnd": "1800000000000",
            "planUsage": {
                "totalPercentUsed": 52,
                "autoPercentUsed": 20,
                "apiPercentUsed": 75
            },
            "spendLimitUsage": {
                "individualLimit": "5000",
                "individualUsed": "1250"
            }
        });
        let plan_info = json!({
            "planName": "Pro",
            "includedUsagePeriod": "INCLUDED_USAGE_PERIOD_WEEKLY",
            "includedUsageResetsAt": 1799000000
        });
        let fetched = parse_usage(&period, Some(&plan_info)).unwrap();
        assert_eq!(fetched.plan, "Pro");
        assert_eq!(fetched.limits.len(), 2);
        assert_eq!(fetched.limits[0].label, "Weekly (7-day)");
        assert!((fetched.limits[0].percent - 0.52).abs() < 1e-6);
        assert_eq!(fetched.limits[0].ticks.len(), 2);
        assert_eq!(fetched.limits[1].label, "Spend limit");
        assert_eq!(fetched.limits[1].used_label, "$12.50 / $50.00");
    }
}
