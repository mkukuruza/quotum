//! Factory Droid: the CLI's own login, read-only, and `/api/billing/limits`.
//!
//! The login is AES-256-GCM sealed in `~/.factory/auth.v2.keyring`; its key
//! sits in the Secret Service. Only the access token and the organisation
//! are read. The refresh token is never touched, kept or written.

use super::{
    Account, Ctx, Failure, FetchResult, Fetched, Provider, http_failure, transport_failure,
};
use crate::creds;
use crate::error::{QuotumError, Result};
use crate::fs_safe;
use crate::model::{Balance, EntryStatus, LimitTick, LimitWindow};
use crate::process;
use crate::time::reset_text;
use aes_gcm::AesGcm;
use aes_gcm::aead::consts::U16;
use aes_gcm::aead::generic_array::GenericArray;
use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::aes::Aes256;
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use serde_json::Value;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

const HOST: &str = "api.factory.ai";
const LIMITS_URL: &str = "https://api.factory.ai/api/billing/limits";
const KEYRING_FILE: &str = "auth.v2.keyring";
const KEY_FILE: &str = "auth.v2.key";
const FILE_STORE: &str = "auth.v2.file";
const FILE_LIMIT: usize = 64 * 1024;

type DroidGcm = AesGcm<Aes256, U16>;

pub(crate) struct Droid;

pub struct Login {
    pub access_token: String,
    pub org_id: String,
    pub expired: bool,
}

fn factory_dir() -> PathBuf {
    creds::home().join(".factory")
}

fn printable(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| (0x21..=0x7E).contains(&b))
}

/// `iv_b64:tag_b64:ciphertext_b64`; the tag rides in the middle, GCM wants
/// it after the ciphertext.
pub fn decrypt(key: &[u8; 32], envelope: &str) -> Result<Vec<u8>> {
    let mut parts = envelope.trim().split(':');
    let (Some(iv), Some(tag), Some(ct), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(QuotumError::Crypto);
    };
    let decode = |s: &str| STANDARD.decode(s).map_err(|_| QuotumError::Crypto);
    let (iv, tag, mut sealed) = (decode(iv)?, decode(tag)?, decode(ct)?);
    if iv.len() != 16 || tag.len() != 16 {
        return Err(QuotumError::Crypto);
    }
    sealed.extend_from_slice(&tag);
    DroidGcm::new(GenericArray::from_slice(key))
        .decrypt(GenericArray::from_slice(&iv), sealed.as_ref())
        .map_err(|_| QuotumError::Crypto)
}

fn jwt_exp(token: &str) -> Option<i64> {
    let payload = URL_SAFE_NO_PAD.decode(token.split('.').nth(1)?).ok()?;
    serde_json::from_slice::<Value>(&payload)
        .ok()?
        .get("exp")?
        .as_i64()
}

pub fn login_from_plaintext(plain: &[u8], now_secs: i64) -> Result<Login> {
    let doc: Value = serde_json::from_slice(plain)?;
    let token = doc
        .get("access_token")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let org = doc
        .get("active_organization_id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !printable(token) || !(org.is_empty() || printable(org)) {
        return Err(QuotumError::Credentials(
            "the Droid login holds no usable token",
        ));
    }
    Ok(Login {
        expired: jwt_exp(token).is_some_and(|exp| exp <= now_secs),
        access_token: token.to_string(),
        org_id: org.to_string(),
    })
}

fn keyring_key() -> Result<[u8; 32]> {
    let mut command = Command::new("secret-tool");
    command.args([
        "lookup",
        "service",
        "Factory CLI",
        "account",
        "auth-encryption-key",
    ]);
    for var in [
        "FACTORY_API_KEY",
        "ANTHROPIC_API_KEY",
        "OPENAI_API_KEY",
        "OPENROUTER_API_KEY",
    ] {
        command.env_remove(var);
    }
    let out = process::run(&mut command, Duration::from_secs(5))
        .map_err(|_| QuotumError::Credentials("the Secret Service could not be queried"))?;
    if !out.success {
        return Err(QuotumError::Credentials(if out.stderr_empty {
            "no Factory CLI key in the Secret Service; run `droid` once"
        } else {
            "the Secret Service could not be queried"
        }));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let raw = STANDARD
        .decode(text.trim())
        .map_err(|_| QuotumError::Credentials("the Factory CLI key is malformed"))?;
    <[u8; 32]>::try_from(raw.as_slice())
        .map_err(|_| QuotumError::Credentials("the Factory CLI key is malformed"))
}

fn login(now_secs: i64) -> Result<Login> {
    if let Some(key) = creds::env_nonempty("FACTORY_API_KEY")
        && printable(&key)
    {
        return Ok(Login {
            access_token: key,
            org_id: String::new(),
            expired: false,
        });
    }
    let dir = factory_dir();
    let sealed = |name: &str| fs_safe::read_regular_bounded(&dir.join(name), FILE_LIMIT).ok();
    if let Some(blob) = sealed(KEYRING_FILE) {
        let key = keyring_key()?;
        let text = String::from_utf8(blob).map_err(|_| QuotumError::Crypto)?;
        return login_from_plaintext(&decrypt(&key, &text)?, now_secs);
    }
    if let (Some(blob), Some(key_text)) = (sealed(FILE_STORE), sealed(KEY_FILE)) {
        let raw = STANDARD
            .decode(String::from_utf8_lossy(&key_text).trim())
            .map_err(|_| QuotumError::Crypto)?;
        let key = <[u8; 32]>::try_from(raw.as_slice()).map_err(|_| QuotumError::Crypto)?;
        let text = String::from_utf8(blob).map_err(|_| QuotumError::Crypto)?;
        return login_from_plaintext(&decrypt(&key, &text)?, now_secs);
    }
    Err(QuotumError::Credentials(
        "no Droid login found; run `droid` once",
    ))
}

fn window(label: &str, node: Option<&Value>) -> Option<LimitWindow> {
    let node = node?.as_object()?;
    let used = node.get("usedPercent")?.as_f64()?;
    Some(LimitWindow::new(
        label,
        used / 100.0,
        reset_text(node.get("windowEnd")),
    ))
}

/// Standard windows are the rows; an active Core pool rides on the same
/// window as a tick, and an unused Core pool (all zeros, no reset) adds nothing.
pub fn parse_limits(root: &Value) -> Result<(Vec<LimitWindow>, Option<Balance>)> {
    let limits = root
        .get("limits")
        .and_then(Value::as_object)
        .ok_or(QuotumError::Schema("no limits object"))?;
    if !limits.contains_key("standard") && !limits.contains_key("core") {
        return Err(QuotumError::Schema("no standard or core bucket"));
    }
    let kinds = [
        ("fiveHour", "Session (5-hour)"),
        ("weekly", "Weekly (7-day)"),
        ("monthly", "Monthly"),
    ];
    let mut rows = Vec::new();
    for (key, label) in kinds {
        let standard = window(label, limits.get("standard").and_then(|b| b.get(key)));
        let core = window("Core", limits.get("core").and_then(|b| b.get(key)))
            .filter(|c| c.percent > 0.0 || !c.resets_at.is_empty());
        match (standard, core) {
            (Some(mut row), Some(core)) => {
                row.ticks.push(LimitTick {
                    label: "Core".into(),
                    percent: core.percent,
                });
                rows.push(row);
            }
            (Some(row), None) => rows.push(row),
            (None, Some(mut core)) => {
                core.label = format!("Core {label}");
                rows.push(core);
            }
            (None, None) => {}
        }
    }
    let cents = root.get("extraUsageBalanceCents").and_then(Value::as_i64);
    let allowed = root.get("extraUsageAllowed").and_then(Value::as_bool) != Some(false);
    #[allow(clippy::cast_precision_loss)]
    let balance = cents.filter(|c| *c > 0 && allowed).map(|c| Balance {
        remaining: c as f64 / 100.0,
        funded: 0.0,
        currency: "USD".into(),
    });
    Ok((rows, balance))
}

fn tier_label() -> String {
    let doc = creds::read_json(&factory_dir().join("org-managed-settings.cache.json"));
    let tier = doc
        .as_ref()
        .and_then(|d| d.get("factoryTier"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    tier.split(['_', '-'])
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut chars = w.chars();
            chars
                .next()
                .map(|c| c.to_uppercase().collect::<String>() + chars.as_str())
                .unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

impl Provider for Droid {
    fn id(&self) -> String {
        "droid".into()
    }
    fn name(&self) -> String {
        "Droid".into()
    }
    fn accounts(&self) -> Vec<Account> {
        let dir = factory_dir();
        let present = creds::env_nonempty("FACTORY_API_KEY").is_some()
            || dir.join(KEYRING_FILE).is_file()
            || dir.join(FILE_STORE).is_file();
        present.then(Account::single).into_iter().collect()
    }

    fn fetch(&self, ctx: &Ctx, _account: &Account) -> FetchResult {
        let login = login(ctx.now_ms / 1000).map_err(|e| Failure::auth(&e.to_string()))?;
        if login.expired {
            return Err(Failure::new(
                EntryStatus::Paused,
                "Limits paused",
                "The Droid login lapsed. Run `droid` once to renew it.",
            ));
        }
        let bearer = format!("Bearer {}", login.access_token);
        let resp = ctx
            .http
            .get(
                LIMITS_URL,
                &[HOST],
                &[("Authorization", &bearer), ("Accept", "application/json")],
            )
            .map_err(|e| {
                if e.is_transport() {
                    transport_failure("Factory")
                } else {
                    Failure::unavailable("Factory", &e.to_string())
                }
            })?;
        if !(200..300).contains(&resp.status) {
            return Err(http_failure("Factory", resp.status));
        }
        let body = resp
            .json
            .ok_or_else(|| Failure::unavailable("Factory", "Factory sent no JSON."))?;
        let (limits, balance) =
            parse_limits(&body).map_err(|e| Failure::unavailable("Factory", &e.to_string()))?;
        Ok(Fetched {
            plan: tier_label(),
            limits,
            balance,
            ..Fetched::default()
        })
    }
}
