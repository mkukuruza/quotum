//! Kimi Code: session/weekly/monthly quotas from api.kimi.com or api.kimi.ai.
//!
//! Reads Kimi Code 2.x global-region scoped credentials (`kimi-code-env-*.json`
//! referenced by `config.toml`), the default `kimi-code.json` slot, legacy
//! `~/.kimi/credentials`, or Pi credentials. Read-only: never refreshes tokens.

use super::{
    Account, Ctx, Failure, FetchResult, Fetched, Provider, finite_number, http_failure,
    transport_failure,
};
use crate::creds;
use crate::model::{EntryStatus, LimitWindow, clamp01, safe_id};
use crate::time::{now_unix_secs, parse_epoch_flexible, reset_text};
use serde_json::Value;
use std::path::{Path, PathBuf};

const ALLOWED_HOSTS: &[&str] = &["api.kimi.com", "api.kimi.ai"];
const PI_IDS: &[&str] = &[
    "kimi-coding",
    "kimi-code",
    "kimi-code-plan-global",
    "kimi-code-plan-cn",
];

pub(crate) struct Kimi;

struct Creds {
    token: String,
    host: String,
    expired: bool,
}

fn code_home() -> PathBuf {
    creds::env_nonempty("KIMI_CODE_HOME")
        .map_or_else(|| creds::home().join(".kimi-code"), PathBuf::from)
}

fn legacy_home() -> PathBuf {
    creds::env_nonempty("KIMI_SHARE_DIR").map_or_else(|| creds::home().join(".kimi"), PathBuf::from)
}

fn cred_dir() -> Option<PathBuf> {
    let explicit =
        creds::env_nonempty("KIMI_CODE_HOME").map(|h| PathBuf::from(h).join("credentials"));
    if let Some(dir) = explicit {
        return dir.is_dir().then_some(dir);
    }
    [
        code_home().join("credentials"),
        legacy_home().join("credentials"),
    ]
    .into_iter()
    .find(|dir| dir.join("kimi-code.json").is_file() || has_scoped_file(dir))
}

fn scoped_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("kimi-code-env-") && n.ends_with(".json"))
        })
        .collect();
    files.sort();
    files
}

fn has_scoped_file(dir: &Path) -> bool {
    !scoped_files(dir).is_empty()
}

fn strip_toml_value(raw: &str) -> String {
    let v = raw.trim();
    if let Some(inner) = v.strip_prefix('"').and_then(|s| s.split('"').next()) {
        return inner.to_string();
    }
    if let Some(inner) = v.strip_prefix('\'').and_then(|s| s.split('\'').next()) {
        return inner.to_string();
    }
    v.split('#').next().unwrap_or_default().trim().to_string()
}

/// Minimal TOML reader for `[providers.*.oauth]` sections: extracts
/// `(key_id, oauth_host)` prioritizing sections ending with `kimi-code`.
pub(crate) fn parse_config_oauth(toml: &str) -> Vec<(String, String)> {
    let mut entries: Vec<(bool, String, String)> = Vec::new();
    let mut current: Option<(bool, String, String)> = None;

    let flush = |cur: &mut Option<(bool, String, String)>,
                 out: &mut Vec<(bool, String, String)>| {
        if let Some((preferred, key, host)) = cur.take()
            && !key.is_empty()
        {
            out.push((preferred, key, host));
        }
    };

    for line in toml.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some(header) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            flush(&mut current, &mut entries);
            let normalized = header.trim().replace('"', "");
            if normalized.starts_with("providers.") && normalized.ends_with(".oauth") {
                let provider_name = normalized
                    .trim_start_matches("providers.")
                    .trim_end_matches(".oauth");
                let preferred = provider_name.ends_with("kimi-code");
                current = Some((preferred, String::new(), String::new()));
            }
            continue;
        }
        let Some((_, key_slot, host_slot)) = current.as_mut() else {
            continue;
        };
        if let Some((k, v)) = trimmed.split_once('=') {
            match k.trim() {
                "key" => {
                    let val = strip_toml_value(v);
                    if let Some(rest) = val.strip_prefix("oauth/")
                        && !rest.contains('/')
                        && safe_id(rest)
                    {
                        *key_slot = rest.to_string();
                    }
                }
                "oauth_host" => {
                    *host_slot = strip_toml_value(v);
                }
                _ => {}
            }
        }
    }
    flush(&mut current, &mut entries);
    entries.sort_by_key(|(preferred, _, _)| !*preferred);
    entries
        .into_iter()
        .map(|(_, key, host)| (key, host))
        .collect()
}

fn select_host(oauth_host: &str) -> &'static str {
    let base_env = creds::env_nonempty("KIMI_CODE_BASE_URL").unwrap_or_default();
    let oauth_env = creds::env_nonempty("KIMI_CODE_OAUTH_HOST")
        .or_else(|| creds::env_nonempty("KIMI_OAUTH_HOST"))
        .unwrap_or_default();
    for hint in [oauth_host, base_env.as_str(), oauth_env.as_str()] {
        if hint.to_ascii_lowercase().contains("kimi.ai") {
            return "api.kimi.ai";
        }
    }
    "api.kimi.com"
}

fn resolve_cred_file(dir: &Path, home: &Path) -> Option<(PathBuf, String)> {
    let default = dir.join("kimi-code.json");
    if default.is_file() {
        return Some((default, String::new()));
    }
    if let Ok(bytes) = crate::fs_safe::read_regular_bounded(&home.join("config.toml"), 128 * 1024)
        && let Ok(text) = std::str::from_utf8(&bytes)
    {
        for (key, oauth_host) in parse_config_oauth(text) {
            let candidate = dir.join(format!("{key}.json"));
            if candidate.is_file() {
                return Some((candidate, oauth_host));
            }
        }
    }
    let files = scoped_files(dir);
    if files.len() == 1 {
        return Some((files[0].clone(), String::new()));
    }
    None
}

fn load_creds() -> Option<Creds> {
    if let Some(key) = creds::env_nonempty("KIMI_API_KEY") {
        return Some(Creds {
            token: key,
            host: select_host("").into(),
            expired: false,
        });
    }
    if let Some(dir) = cred_dir()
        && let Some((path, oauth_host)) = resolve_cred_file(&dir, &code_home())
        && let Some(doc) = creds::read_json(&path)
        && let Some(token) = doc
            .get("access_token")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        let expired = doc
            .get("expires_at")
            .and_then(parse_epoch_flexible)
            .is_some_and(|exp| exp <= now_unix_secs());
        return Some(Creds {
            token: token.to_string(),
            host: select_host(&oauth_host).into(),
            expired,
        });
    }
    if let Some(doc) = creds::pi_auth_json()
        && let Some((id, tok)) = PI_IDS
            .iter()
            .find_map(|id| Some((*id, doc.get(*id).and_then(creds::api_key_in_entry)?)))
    {
        let host = if id.ends_with("global") {
            "api.kimi.ai"
        } else {
            select_host("")
        };
        return Some(Creds {
            token: tok,
            host: host.into(),
            expired: false,
        });
    }
    if let Some(tok) = creds::pi_model_keys(PI_IDS, "api.kimi.ai")
        .into_iter()
        .next()
    {
        return Some(Creds {
            token: tok,
            host: "api.kimi.ai".into(),
            expired: false,
        });
    }
    creds::pi_model_keys(PI_IDS, "api.kimi.com")
        .into_iter()
        .next()
        .map(|tok| Creds {
            token: tok,
            host: "api.kimi.com".into(),
            expired: false,
        })
}

fn has_creds() -> bool {
    if creds::env_nonempty("KIMI_API_KEY").is_some() {
        return true;
    }
    if let Some(dir) = cred_dir()
        && resolve_cred_file(&dir, &code_home()).is_some()
    {
        return true;
    }
    creds::pi_auth_json().is_some_and(|doc| {
        PI_IDS
            .iter()
            .any(|id| doc.get(*id).is_some_and(creds::has_api_key_in_entry))
    }) || creds::has_pi_model_keys(PI_IDS, "api.kimi.com")
        || creds::has_pi_model_keys(PI_IDS, "api.kimi.ai")
}

fn reset_from(detail: &Value) -> String {
    ["reset_at", "resetAt", "reset_time", "resetTime"]
        .iter()
        .find_map(|k| {
            let text = reset_text(detail.get(*k));
            (!text.is_empty()).then_some(text)
        })
        .unwrap_or_default()
}

fn limit_row(detail: &Value, default_label: &str) -> Option<LimitWindow> {
    let limit = finite_number(detail.get("limit")).filter(|v| *v > 0.0)?;
    let used = finite_number(detail.get("used")).or_else(|| {
        let rem = finite_number(detail.get("remaining"))?;
        Some((limit - rem).max(0.0))
    })?;
    let label = detail
        .get("name")
        .or_else(|| detail.get("title"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(default_label);
    Some(LimitWindow::new(
        label,
        clamp01(used / limit),
        reset_from(detail),
    ))
}

fn window_label(entry: &Value, detail: &Value, window: &Value, idx: usize) -> String {
    for key in ["name", "title", "scope"] {
        if let Some(s) = entry
            .get(key)
            .or_else(|| detail.get(key))
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            return s.to_string();
        }
    }
    let duration = finite_number(
        window
            .get("duration")
            .or_else(|| entry.get("duration"))
            .or_else(|| detail.get("duration")),
    )
    .map(|v| v as i64);
    let unit = window
        .get("timeUnit")
        .or_else(|| entry.get("timeUnit"))
        .or_else(|| detail.get("timeUnit"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_ascii_uppercase();
    if let Some(d) = duration.filter(|d| *d > 0) {
        if unit.contains("MINUTE") {
            return if d == 300 {
                "Session (5-hour)".into()
            } else {
                format!("{d}m limit")
            };
        }
        if unit.contains("HOUR") {
            return format!("{d}h limit");
        }
        if unit.contains("DAY") {
            return if d == 7 {
                "Weekly (7-day)".into()
            } else {
                format!("{d}d limit")
            };
        }
        return format!("{d} limit");
    }
    format!("Limit #{}", idx + 1)
}

pub(crate) fn parse_usage(data: &Value) -> Option<Vec<LimitWindow>> {
    if let Some(usages) = data.get("usages").and_then(Value::as_object) {
        let mut limits = Vec::new();
        for (key, label) in [
            ("limit_5h", "Session (5-hour)"),
            ("limit_7d", "Weekly (7-day)"),
            ("limit_month_total", "Monthly"),
            ("limit_month_code", "Code Monthly"),
        ] {
            let Some(detail) = usages.get(key) else {
                continue;
            };
            let Some(ratio) = finite_number(detail.get("used_ratio")) else {
                continue;
            };
            limits.push(LimitWindow::new(label, clamp01(ratio), reset_from(detail)));
        }
        return (!limits.is_empty()).then_some(limits);
    }
    let mut limits = Vec::new();
    if let Some(usage) = data.get("usage").filter(|v| v.is_object())
        && let Some(row) = limit_row(usage, "Weekly (7-day)")
    {
        limits.push(row);
    }
    if let Some(entries) = data.get("limits").and_then(Value::as_array) {
        for (idx, entry) in entries.iter().enumerate() {
            if !entry.is_object() {
                continue;
            }
            let detail = entry
                .get("detail")
                .filter(|v| v.is_object())
                .unwrap_or(entry);
            let window = entry
                .get("window")
                .filter(|v| v.is_object())
                .unwrap_or(entry);
            if let Some(row) = limit_row(detail, &window_label(entry, detail, window, idx)) {
                limits.push(row);
            }
        }
    }
    (!limits.is_empty()).then_some(limits)
}

impl Provider for Kimi {
    fn id(&self) -> String {
        "kimi".into()
    }
    fn name(&self) -> String {
        "Kimi Code".into()
    }
    fn accounts(&self) -> Vec<Account> {
        has_creds().then(Account::single).into_iter().collect()
    }
    fn fetch(&self, ctx: &Ctx, _account: &Account) -> FetchResult {
        let Some(creds) = load_creds() else {
            return Err(Failure::auth(
                "Set KIMI_API_KEY or sign in with `kimi login`.",
            ));
        };
        if creds.expired {
            return Err(Failure::new(
                EntryStatus::Paused,
                "Limits paused",
                "Kimi access token lapsed. Run `kimi` to refresh it.",
            ));
        }
        let url = format!("https://{}/coding/v1/usages", creds.host);
        let bearer = format!("Bearer {}", creds.token);
        let answer = ctx
            .http
            .get(
                &url,
                ALLOWED_HOSTS,
                &[("Authorization", &bearer), ("Accept", "application/json")],
            )
            .map_err(|e| {
                if e.is_transport() {
                    transport_failure("Kimi Code")
                } else {
                    Failure::unavailable("Kimi Code", &e.to_string())
                }
            })?;
        let body = match (answer.status, answer.json) {
            (200..=299, Some(json)) => json,
            (200..=299, None) => {
                return Err(Failure::unavailable(
                    "Kimi Code",
                    "The usage response was not JSON.",
                ));
            }
            (status, _) => return Err(http_failure("Kimi Code", status)),
        };
        let limits = parse_usage(&body).ok_or_else(|| {
            Failure::unavailable("Kimi Code", "No quota windows in Kimi's response.")
        })?;
        Ok(Fetched {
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
    fn toml_parser_finds_scoped_kimi_code_oauth_and_host() {
        let toml = r#"
[providers."other".oauth]
key = "oauth/other-env-1"
oauth_host = "https://auth.kimi.com"

[providers."managed:kimi-code".oauth]
storage = "file"
key = "oauth/kimi-code-env-0e4f99c6"
oauth_host = "https://auth.kimi.ai"
"#;
        let parsed = parse_config_oauth(toml);
        assert_eq!(parsed[0].0, "kimi-code-env-0e4f99c6");
        assert_eq!(select_host(&parsed[0].1), "api.kimi.ai");
        assert_eq!(parsed[1].0, "other-env-1");
    }

    #[test]
    fn parse_usage_supports_modern_and_legacy_shapes() {
        let modern = json!({
            "usages": {
                "limit_5h": { "used_ratio": 0.42, "reset_at": "2026-12-27T05:00:00.123456789Z" },
                "limit_month_code": { "used_ratio": 0.75, "resetAt": "2027-01-01T00:00:00Z" }
            }
        });
        let limits = parse_usage(&modern).unwrap();
        assert_eq!(limits.len(), 2);
        assert_eq!(limits[0].label, "Session (5-hour)");
        assert_eq!(limits[0].resets_at, "2026-12-27T05:00:00Z");
        assert_eq!(limits[1].label, "Code Monthly");

        let legacy = json!({
            "limits": [{
                "detail": { "limit": 100, "remaining": 25, "resetTime": 1800000000 },
                "window": { "duration": 300, "timeUnit": "TIME_UNIT_MINUTE" }
            }]
        });
        let limits = parse_usage(&legacy).unwrap();
        assert_eq!(limits[0].label, "Session (5-hour)");
        assert!((limits[0].percent - 0.75).abs() < 1e-6);
    }
}
