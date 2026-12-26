//! The one JSON shape the panel reads, and the text hygiene around it.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub(crate) const SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryStatus {
    Ok,
    Stale,
    Paused,
    AuthRequired,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LimitTick {
    pub label: String,
    pub percent: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LimitWindow {
    pub label: String,
    /// 0.0..=1.0 of the window spent.
    pub percent: f64,
    /// RFC 3339, empty when the window has not started or reports no reset.
    pub resets_at: String,
    /// Absolute figures when the provider meters money, e.g. `$5.24 / $20`.
    pub used_label: String,
    /// Model-scoped allowances sharing this window's clock.
    pub ticks: Vec<LimitTick>,
}

impl LimitWindow {
    pub fn new(label: &str, percent: f64, resets_at: String) -> Self {
        Self {
            label: sanitize_display(label, 48),
            percent: clamp01(percent),
            resets_at,
            used_label: String::new(),
            ticks: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Balance {
    pub remaining: f64,
    /// 0 when the provider never says how much was bought.
    pub funded: f64,
    pub currency: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub id: String,
    pub provider_id: String,
    pub provider_name: String,
    pub account_id: String,
    pub account_label: String,
    pub email: String,
    pub plan: String,
    pub active: bool,
    pub can_switch: bool,
    pub can_launch: bool,
    pub icon_id: String,
    pub limits: Vec<LimitWindow>,
    pub balance: Option<Balance>,
    pub status: EntryStatus,
    pub status_text: String,
    pub help_text: String,
    pub fetched_at_ms: i64,
    pub next_poll_ms: i64,
    pub stale: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub schema_version: u32,
    pub generated_at: String,
    pub entries: Vec<Entry>,
}

pub(crate) fn clamp01(value: f64) -> f64 {
    if value.is_finite() {
        value.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn is_bidi_control(c: char) -> bool {
    matches!(
        c,
        '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{200E}' | '\u{200F}' | '\u{061C}'
    )
}

/// Text from the network or a file reaches tooltips and notifications.
/// Control characters, bidi overrides and angle brackets (rich-text
/// markup) go; the length is capped.
pub fn sanitize_display(text: &str, max_chars: usize) -> String {
    text.chars()
        .filter(|c| !c.is_control() && !is_bidi_control(*c) && !matches!(c, '<' | '>'))
        .take(max_chars)
        .collect::<String>()
        .trim()
        .to_string()
}

/// A name safe to put in a path or an argument: no dots first, no slashes.
pub(crate) fn safe_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && !id.starts_with('.')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

#[derive(Debug, Clone, Default)]
pub struct Account {
    pub id: String,
    pub label: String,
    pub email: String,
    pub plan: String,
    pub primary: bool,
    pub active: bool,
    /// The account's own home directory, when it has one.
    pub home: Option<PathBuf>,
}

impl Account {
    pub fn single() -> Self {
        Self {
            id: "main".into(),
            label: "main".into(),
            primary: true,
            active: true,
            ..Self::default()
        }
    }
}
