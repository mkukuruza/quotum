//! Where things live, and how a secret string is read from a file or env.

use crate::fs_safe;
use crate::process;
use base64::Engine;
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Duration;

pub(crate) fn home() -> PathBuf {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map_or_else(|| PathBuf::from("/"), PathBuf::from)
}

fn xdg(var: &str, fallback: &str) -> PathBuf {
    std::env::var_os(var)
        .filter(|v| !v.is_empty())
        .map_or_else(|| home().join(fallback), PathBuf::from)
}

pub(crate) fn data_home() -> PathBuf {
    xdg("XDG_DATA_HOME", ".local/share")
}
pub(crate) fn state_home() -> PathBuf {
    xdg("XDG_STATE_HOME", ".local/state")
}
pub(crate) fn config_home() -> PathBuf {
    xdg("XDG_CONFIG_HOME", ".config")
}
pub(crate) fn cache_home() -> PathBuf {
    xdg("XDG_CACHE_HOME", ".cache")
}

pub(crate) fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

const JSON_LIMIT: usize = 4 * 1024 * 1024;

/// A JSON document from disk, `None` on any problem (missing, unsafe,
/// oversized, malformed): one broken store must not mask a working one.
pub(crate) fn read_json(path: &std::path::Path) -> Option<Value> {
    let bytes = fs_safe::read_regular_bounded(path, JSON_LIMIT).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn looks_like_env_name(text: &str) -> bool {
    text.bytes().next().is_some_and(|b| b.is_ascii_uppercase())
        && text
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

const STRIPPED_ENV: &[&str] = &[
    "FACTORY_API_KEY",
    "ANTHROPIC_API_KEY",
    "OPENAI_API_KEY",
    "OPENROUTER_API_KEY",
    "COMMAND_CODE_API_KEY",
    "COMMANDCODE_API_KEY",
    "OPENCODE_API_KEY",
    "OPENCODE_GO_API_KEY",
    "DEEPSEEK_API_KEY",
    "ZAI_API_KEY",
    "ZHIPU_API_KEY",
    "SYNTHETIC_API_KEY",
    "COPILOT_QUOTA_TOKEN",
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "KIMI_API_KEY",
    "MINIMAX_API_KEY",
    "MISTRAL_API_KEY",
    "OLLAMA_API_KEY",
    "CURSOR_AUTH_TOKEN",
    "CURSOR_API_KEY",
    "AMP_API_KEY",
];

fn safe_attr_token(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= 128
        && !token.starts_with('-')
        && token.bytes().all(|b| {
            (0x21..=0x7E).contains(&b)
                && !matches!(
                    b,
                    b'"' | b'\'' | b'`' | b'$' | b';' | b'|' | b'&' | b'<' | b'>' | b'\\'
                )
        })
}

/// pi keeps some keys as `!secret-tool lookup <attr> <value> ...`. That one
/// form, and only that form, is understood: no shell, an even number of
/// plain attribute words. Anything else starting with `!` is not run.
pub fn parse_secret_tool_lookup(raw: &str) -> Option<Vec<String>> {
    let text = raw.trim();
    if text.len() > 512 {
        return None;
    }
    let tokens: Vec<&str> = text.strip_prefix('!')?.split_ascii_whitespace().collect();
    if tokens.first() != Some(&"secret-tool") || tokens.get(1) != Some(&"lookup") {
        return None;
    }
    let attrs = &tokens[2..];
    let shape_ok = (2..=8).contains(&attrs.len()) && attrs.len().is_multiple_of(2);
    (shape_ok && attrs.iter().all(|t| safe_attr_token(t)))
        .then(|| attrs.iter().map(|s| (*s).to_string()).collect())
}

fn printable_secret(text: &str) -> bool {
    !text.is_empty() && text.len() <= 4096 && text.bytes().all(|b| (0x21..=0x7E).contains(&b))
}

/// Memory only for this process; never written, never logged.
fn run_secret_tool_lookup(attrs: &[String]) -> Option<String> {
    static MEMO: OnceLock<Mutex<HashMap<Vec<String>, Option<String>>>> = OnceLock::new();
    let memo = MEMO.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(hit) = memo
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(attrs)
    {
        return hit.clone();
    }
    let mut command = Command::new("secret-tool");
    command.arg("lookup").args(attrs);
    for var in STRIPPED_ENV {
        command.env_remove(var);
    }
    let value = process::run(&mut command, Duration::from_secs(5))
        .ok()
        .filter(|out| out.success)
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| printable_secret(s));
    memo.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(attrs.to_vec(), value.clone());
    value
}

/// Direct Secret Service lookup without a shell, validating attributes first.
pub(crate) fn secret_tool_lookup(attrs: &[&str]) -> Option<String> {
    if !(2..=8).contains(&attrs.len()) || !attrs.len().is_multiple_of(2) {
        return None;
    }
    if !attrs.iter().all(|t| safe_attr_token(t)) {
        return None;
    }
    let owned: Vec<String> = attrs.iter().map(|s| (*s).to_string()).collect();
    run_secret_tool_lookup(&owned)
}

/// Runs a read-only SQLite query through the system `sqlite3` CLI with a 3s timeout.
pub(crate) fn sqlite_readonly_query(db: &Path, sql: &str) -> Option<Vec<Value>> {
    if !db.is_file() {
        return None;
    }
    let mut command = Command::new("sqlite3");
    command.args(["-readonly", "-json", &db.to_string_lossy(), sql]);
    for var in STRIPPED_ENV {
        command.env_remove(var);
    }
    let out = process::run(&mut command, Duration::from_secs(3)).ok()?;
    if !out.success || out.stdout.is_empty() {
        return None;
    }
    serde_json::from_slice::<Vec<Value>>(&out.stdout).ok()
}

/// Active credentials in OpenCode's `opencode.db` for the named integration IDs.
pub(crate) fn opencode_db_credentials(integrations: &[&str]) -> Vec<(String, Value)> {
    let valid: Vec<&str> = integrations
        .iter()
        .copied()
        .filter(|id| {
            !id.is_empty()
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        })
        .collect();
    if valid.is_empty() {
        return Vec::new();
    }
    let quoted = valid
        .iter()
        .map(|id| format!("'{id}'"))
        .collect::<Vec<_>>()
        .join(",");
    let sql = format!(
        "SELECT integration_id, value FROM credential WHERE active = 1 AND integration_id IN ({quoted}) ORDER BY time_updated DESC"
    );
    let db = data_home().join("opencode/opencode.db");
    let Some(rows) = sqlite_readonly_query(&db, &sql) else {
        return Vec::new();
    };
    rows.into_iter()
        .filter_map(|row| {
            let id = row.get("integration_id")?.as_str()?.to_string();
            let raw = row.get("value")?.as_str()?;
            let parsed = serde_json::from_str::<Value>(raw).ok()?;
            Some((id, parsed))
        })
        .collect()
}

/// Decodes the payload segment of a JWT without verifying the signature
/// (used only to inspect local expiry/email metadata before calling the API).
pub(crate) fn jwt_payload(token: &str) -> Option<Value> {
    let segment = token.split('.').nth(1)?;
    let trimmed = segment.trim_end_matches('=');
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(trimmed)
        .ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Whether `raw` names a key, without asking the Secret Service for it.
pub(crate) fn has_secret_ref(raw: &str) -> bool {
    let text = raw.trim();
    if text.starts_with('!') {
        return parse_secret_tool_lookup(text).is_some();
    }
    let named = text
        .strip_prefix("${")
        .and_then(|t| t.strip_suffix('}'))
        .or_else(|| text.strip_prefix('$'));
    match named {
        Some(name) => env_nonempty(name).is_some(),
        None => !text.is_empty() && text.len() <= 4096,
    }
}

/// A key as pi and OpenCode write it: a literal, `$NAME`, the NAME of an
/// environment variable, or the one `!secret-tool lookup` form.
pub(crate) fn resolve_secret(raw: &str) -> Option<String> {
    let text = raw.trim();
    if text.starts_with('!') {
        return parse_secret_tool_lookup(text).and_then(|a| run_secret_tool_lookup(&a));
    }
    if text.is_empty() || text.len() > 4096 {
        return None;
    }
    let named = text
        .strip_prefix("${")
        .and_then(|t| t.strip_suffix('}'))
        .or_else(|| text.strip_prefix('$'));
    let value = match named {
        Some(name) => env_nonempty(name)?,
        None if looks_like_env_name(text) => env_nonempty(text).unwrap_or_else(|| text.to_string()),
        None => text.to_string(),
    };
    (value.bytes().all(|b| (0x21..=0x7E).contains(&b))).then_some(value)
}

/// `{"<id>": {"key"|"apiKey"|"access": "..."}}` or `{"<id>": "..."}`.
pub(crate) fn secret_in_entry(entry: &Value) -> Option<String> {
    resolve_secret(raw_in_entry(entry)?)
}

fn raw_in_entry(entry: &Value) -> Option<&str> {
    match entry {
        Value::String(s) => Some(s.as_str()),
        Value::Object(map) => ["key", "apiKey", "api_key", "access", "token"]
            .iter()
            .find_map(|k| map.get(*k).and_then(Value::as_str)),
        _ => None,
    }
}

/// Like `secret_in_entry`, but only says whether a key is there.
pub(crate) fn has_secret_in_entry(entry: &Value) -> bool {
    raw_in_entry(entry).is_some_and(has_secret_ref)
}

fn raw_api_key_in_entry(entry: &Value) -> Option<&str> {
    match entry {
        Value::String(s) => Some(s.as_str()),
        Value::Object(map) => {
            if map.get("type").and_then(Value::as_str) == Some("oauth") {
                return None;
            }
            ["key", "apiKey", "api_key", "token"]
                .iter()
                .find_map(|k| map.get(*k).and_then(Value::as_str))
        }
        _ => None,
    }
}

/// API key only (ignores `type: "oauth"` entries and never reads `"access"`).
pub(crate) fn api_key_in_entry(entry: &Value) -> Option<String> {
    resolve_secret(raw_api_key_in_entry(entry)?)
}

/// Like `api_key_in_entry`, but only checks presence without running `secret-tool`.
pub(crate) fn has_api_key_in_entry(entry: &Value) -> bool {
    raw_api_key_in_entry(entry).is_some_and(has_secret_ref)
}

fn pi_dir() -> PathBuf {
    env_nonempty("PI_CODING_AGENT_DIR").map_or_else(|| home().join(".pi/agent"), PathBuf::from)
}

pub(crate) fn pi_auth_json() -> Option<Value> {
    read_json(&pi_dir().join("auth.json"))
}

pub(crate) fn pi_models_json() -> Option<Value> {
    read_json(&pi_dir().join("models.json"))
}

fn pi_model_raws(ids: &[&str], host: &str) -> Vec<String> {
    let Some(doc) = pi_models_json() else {
        return Vec::new();
    };
    let Some(providers) = doc.get("providers").and_then(Value::as_object) else {
        return Vec::new();
    };
    providers
        .iter()
        .filter(|(id, p)| {
            ids.iter().any(|i| i.eq_ignore_ascii_case(id))
                || p.get("baseUrl")
                    .and_then(Value::as_str)
                    .is_some_and(|u| u.split('/').nth(2) == Some(host))
        })
        .filter_map(|(_, p)| p.get("apiKey").and_then(Value::as_str).map(str::to_string))
        .collect()
}

/// Keys pi keeps in `models.json` for providers whose id is in `ids` or
/// whose `baseUrl` host is `host`.
pub(crate) fn pi_model_keys(ids: &[&str], host: &str) -> Vec<String> {
    pi_model_raws(ids, host)
        .iter()
        .filter_map(|r| resolve_secret(r))
        .collect()
}

/// Whether pi names such a key; nothing is resolved or run.
pub(crate) fn has_pi_model_keys(ids: &[&str], host: &str) -> bool {
    pi_model_raws(ids, host).iter().any(|r| has_secret_ref(r))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn api_key_in_entry_skips_oauth_tokens() {
        let oauth = json!({ "type": "oauth", "access": "tok-123", "refresh": "ref-456" });
        assert_eq!(api_key_in_entry(&oauth), None);
        assert!(!has_api_key_in_entry(&oauth));

        let api_obj = json!({ "type": "api_key", "key": "sk-123" });
        assert_eq!(api_key_in_entry(&api_obj), Some("sk-123".into()));
        assert!(has_api_key_in_entry(&api_obj));

        let plain = json!("sk-456");
        assert_eq!(api_key_in_entry(&plain), Some("sk-456".into()));
        assert!(has_api_key_in_entry(&plain));
    }
}
