//! MiniMax Token Plan: 5-hour and weekly quotas for global and China regions.
//!
//! Host is strictly allowlisted (`api.minimax.io` / `api.minimaxi.com`) and
//! matched to the region of the credential source. OpenCode's SQLite store is
//! checked only for actual active MiniMax rows so unrelated OpenCode installs
//! never produce a ghost row.

use super::{
    Account, Ctx, Failure, FetchResult, Fetched, Provider, finite_number, http_failure,
    transport_failure,
};
use crate::creds;
use crate::model::{LimitWindow, clamp01};
use crate::time::{format_rfc3339_utc, now_unix_secs, parse_epoch_flexible};
use serde_json::Value;
use std::path::PathBuf;

const GLOBAL_HOST: &str = "api.minimax.io";
const CN_HOST: &str = "api.minimaxi.com";
const ALLOWED_HOSTS: &[&str] = &[GLOBAL_HOST, CN_HOST];
const MEDIA_WORDS: &[&str] = &["video", "image", "audio", "vision"];
const STATUS_EXHAUSTED: i64 = 2;
const STATUS_UNLIMITED: i64 = 3;

pub(crate) struct MiniMax;

struct Creds {
    key: String,
    host: &'static str,
}

fn ordered_providers() -> [&'static str; 4] {
    let region = creds::env_nonempty("MINIMAX_REGION")
        .unwrap_or_default()
        .to_ascii_lowercase();
    if region == "cn" {
        [
            "minimax-cn-coding-plan",
            "minimax-cn",
            "minimax-coding-plan",
            "minimax",
        ]
    } else {
        [
            "minimax-coding-plan",
            "minimax",
            "minimax-cn-coding-plan",
            "minimax-cn",
        ]
    }
}

fn host_for_provider(provider: &str) -> &'static str {
    if provider.starts_with("minimax-cn") {
        CN_HOST
    } else {
        GLOBAL_HOST
    }
}

fn host_from_hint(hint: &str) -> Option<&'static str> {
    let lower = hint.to_ascii_lowercase();
    if lower.contains(CN_HOST) {
        Some(CN_HOST)
    } else if lower.contains(GLOBAL_HOST) {
        Some(GLOBAL_HOST)
    } else {
        None
    }
}

fn mmx_creds() -> Option<Creds> {
    let dir =
        creds::env_nonempty("MMX_HOME").map_or_else(|| creds::home().join(".mmx"), PathBuf::from);
    let doc = creds::read_json(&dir.join("config.json"))?;
    let key = doc
        .get("api_key")
        .or_else(|| doc.pointer("/oauth/access_token"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();
    let host = doc
        .get("base_url")
        .or_else(|| doc.pointer("/oauth/resource_url"))
        .and_then(Value::as_str)
        .and_then(host_from_hint)
        .unwrap_or_else(|| {
            for region in [
                creds::env_nonempty("MINIMAX_REGION"),
                doc.get("region")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                doc.pointer("/oauth/region")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            ]
            .into_iter()
            .flatten()
            {
                if region.eq_ignore_ascii_case("cn") {
                    return CN_HOST;
                }
                if region.eq_ignore_ascii_case("global") {
                    return GLOBAL_HOST;
                }
            }
            GLOBAL_HOST
        });
    Some(Creds { key, host })
}

fn key_in_json(doc: &Value, providers: &[&str]) -> Option<(String, &'static str)> {
    for &p in providers {
        if let Some(tok) = doc.get(p).and_then(creds::api_key_in_entry) {
            return Some((tok, host_for_provider(p)));
        }
    }
    None
}

fn opencode_db_creds(providers: &[&str]) -> Option<Creds> {
    let rows = creds::opencode_db_credentials(providers);
    let region = creds::env_nonempty("MINIMAX_REGION")
        .unwrap_or_default()
        .to_ascii_lowercase();
    let mut ranked: Vec<(i32, i32, usize, String, String)> = Vec::new();
    for (id, value) in rows {
        if value.get("type").and_then(Value::as_str) != Some("key") {
            continue;
        }
        let Some(raw_key) = value.get("key").and_then(Value::as_str) else {
            continue;
        };
        let Some(key) = creds::resolve_secret(raw_key) else {
            continue;
        };
        let region_match = match region.as_str() {
            "cn" => i32::from(id.starts_with("minimax-cn")),
            "global" => i32::from(!id.starts_with("minimax-cn")),
            _ => 0,
        };
        let is_plan = i32::from(id.ends_with("-coding-plan"));
        let order = providers.iter().position(|p| *p == id).unwrap_or(99);
        ranked.push((region_match, is_plan, order, id, key));
    }
    ranked.sort_by_key(|(rm, ip, ord, _, _)| (-*rm, -*ip, *ord));
    let (_, _, _, id, key) = ranked.into_iter().next()?;
    Some(Creds {
        key,
        host: host_for_provider(&id),
    })
}

fn load_creds() -> Option<Creds> {
    if let Some(key) = creds::env_nonempty("MINIMAX_API_KEY") {
        let host = if creds::env_nonempty("MINIMAX_REGION")
            .is_some_and(|r| r.eq_ignore_ascii_case("cn"))
        {
            CN_HOST
        } else {
            GLOBAL_HOST
        };
        return Some(Creds { key, host });
    }
    if let Some(c) = mmx_creds() {
        return Some(c);
    }
    let providers = ordered_providers();
    if let Some(c) = opencode_db_creds(&providers) {
        return Some(c);
    }
    for path in [
        creds::data_home().join("opencode/auth.json"),
        creds::home().join(".omp/agent/auth.json"),
    ] {
        if let Some(doc) = creds::read_json(&path)
            && let Some((key, host)) = key_in_json(&doc, &providers)
        {
            return Some(Creds { key, host });
        }
    }
    if let Some(doc) = creds::pi_auth_json()
        && let Some((key, host)) = key_in_json(&doc, &providers)
    {
        return Some(Creds { key, host });
    }
    for host in [GLOBAL_HOST, CN_HOST] {
        if let Some(key) = creds::pi_model_keys(&providers, host).into_iter().next() {
            return Some(Creds { key, host });
        }
    }
    None
}

fn is_media_row(row: &Value) -> bool {
    let name = row
        .get("model_name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_ascii_lowercase();
    MEDIA_WORDS.iter().any(|w| name.contains(w))
}

fn not_in_plan(row: &Value) -> bool {
    finite_number(row.get("current_interval_total_count")) == Some(0.0)
        && finite_number(row.get("current_weekly_total_count")) == Some(0.0)
        && finite_number(row.get("current_interval_status")).map(|v| v as i64)
            == Some(STATUS_UNLIMITED)
        && finite_number(row.get("current_weekly_status")).map(|v| v as i64)
            == Some(STATUS_UNLIMITED)
}

fn window_used(row: &Value, percent_key: &str, status_key: &str) -> Option<f64> {
    match finite_number(row.get(status_key)).map(|v| v as i64) {
        Some(STATUS_EXHAUSTED) => Some(1.0),
        Some(STATUS_UNLIMITED) => None,
        _ => finite_number(row.get(percent_key)).map(|rem| clamp01(1.0 - rem / 100.0)),
    }
}

fn reset_from(row: &Value, end_key: &str, remains_key: &str, now_secs: i64) -> String {
    if let Some(end) = row.get(end_key).and_then(parse_epoch_flexible) {
        return format_rfc3339_utc(end);
    }
    if let Some(rem_ms) = finite_number(row.get(remains_key)).filter(|v| *v > 0.0) {
        return format_rfc3339_utc(now_secs + (rem_ms / 1000.0) as i64);
    }
    String::new()
}

pub(crate) fn parse_quota(payload: &Value, now_secs: i64) -> Result<Vec<LimitWindow>, Failure> {
    if let Some(code) = finite_number(payload.pointer("/base_resp/status_code")).map(|v| v as i64)
        && code != 0
    {
        if matches!(code, 1004 | 2049) {
            return Err(Failure::auth(
                "MiniMax rejected the saved key. Update MINIMAX_API_KEY or sign in again.",
            ));
        }
        let msg = payload
            .pointer("/base_resp/status_msg")
            .and_then(Value::as_str)
            .unwrap_or("MiniMax rejected the quota request.");
        return Err(Failure::unavailable("MiniMax", msg));
    }
    let rows = payload
        .get("model_remains")
        .and_then(Value::as_array)
        .ok_or_else(|| Failure::unavailable("MiniMax", "No Token Plan quotas in response."))?;
    let active: Vec<&Value> = rows
        .iter()
        .filter(|r| r.is_object() && !not_in_plan(r))
        .collect();
    let general = active
        .iter()
        .copied()
        .find(|r| r.get("model_name").and_then(Value::as_str) == Some("general"))
        .or_else(|| active.into_iter().find(|r| !is_media_row(r)))
        .ok_or_else(|| Failure::unavailable("MiniMax", "No usable Token Plan row found."))?;
    let mut limits = Vec::new();
    if let Some(used) = window_used(
        general,
        "current_interval_remaining_percent",
        "current_interval_status",
    ) {
        limits.push(LimitWindow::new(
            "Session (5-hour)",
            used,
            reset_from(general, "end_time", "remains_time", now_secs),
        ));
    }
    if let Some(used) = window_used(
        general,
        "current_weekly_remaining_percent",
        "current_weekly_status",
    ) {
        limits.push(LimitWindow::new(
            "Weekly (7-day)",
            used,
            reset_from(general, "weekly_end_time", "weekly_remains_time", now_secs),
        ));
    }
    if limits.is_empty() {
        return Err(Failure::unavailable(
            "MiniMax",
            "MiniMax returned no percentage-based Token Plan quotas.",
        ));
    }
    Ok(limits)
}

impl Provider for MiniMax {
    fn id(&self) -> String {
        "minimax".into()
    }
    fn name(&self) -> String {
        "MiniMax".into()
    }
    fn can_launch(&self) -> bool {
        false
    }
    fn accounts(&self) -> Vec<Account> {
        load_creds()
            .is_some()
            .then(Account::single)
            .into_iter()
            .collect()
    }
    fn fetch(&self, ctx: &Ctx, _account: &Account) -> FetchResult {
        let Some(creds) = load_creds() else {
            return Err(Failure::auth(
                "Set MINIMAX_API_KEY or sign in to MiniMax in OpenCode.",
            ));
        };
        let url = format!("https://{}/v1/token_plan/remains", creds.host);
        let bearer = format!("Bearer {}", creds.key);
        let answer = ctx
            .http
            .get(
                &url,
                ALLOWED_HOSTS,
                &[
                    ("Authorization", &bearer),
                    ("Content-Type", "application/json"),
                ],
            )
            .map_err(|e| {
                if e.is_transport() {
                    transport_failure("MiniMax")
                } else {
                    Failure::unavailable("MiniMax", &e.to_string())
                }
            })?;
        let body = match (answer.status, answer.json) {
            (200..=299, Some(json)) => json,
            (200..=299, None) => {
                return Err(Failure::unavailable(
                    "MiniMax",
                    "The quota response was not JSON.",
                ));
            }
            (status, _) => return Err(http_failure("MiniMax", status)),
        };
        let limits = parse_quota(&body, now_unix_secs())?;
        Ok(Fetched {
            plan: "Token Plan".into(),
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
    fn parse_quota_skips_media_and_handles_exhausted_and_auth_codes() {
        let payload = json!({
            "base_resp": { "status_code": 0 },
            "model_remains": [
                { "model_name": "video-01", "current_interval_remaining_percent": 10 },
                { "model_name": "MiniMax-M2", "current_interval_total_count": 0, "current_weekly_total_count": 0, "current_interval_status": 3, "current_weekly_status": 3 },
                {
                    "model_name": "general",
                    "current_interval_remaining_percent": 35,
                    "current_interval_status": 1,
                    "remains_time": 3_600_000,
                    "current_weekly_status": 2,
                    "weekly_end_time": 1_800_000_000_000i64
                }
            ]
        });
        let limits = parse_quota(&payload, 1_798_000_000).unwrap();
        assert_eq!(limits.len(), 2);
        assert!((limits[0].percent - 0.65).abs() < 1e-6);
        assert_eq!(limits[0].resets_at, format_rfc3339_utc(1_798_003_600));
        assert_eq!(limits[1].percent, 1.0);

        let bad_key = json!({ "base_resp": { "status_code": 2049, "status_msg": "invalid" } });
        assert_eq!(
            parse_quota(&bad_key, 0).unwrap_err().status,
            crate::model::EntryStatus::AuthRequired
        );
    }
}
