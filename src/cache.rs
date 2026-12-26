//! Normalized results on disk, keyed by a hash of the account, never by a
//! credential and never holding one.

use crate::creds;
use crate::error::Result;
use crate::fs_safe;
use crate::model::Entry;
use crate::time::parse_rfc3339_to_epoch_secs;
use ring::digest::{SHA256, digest};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

const CACHE_LIMIT: usize = 256 * 1024;

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct CacheFile {
    pub entry: Option<Entry>,
    pub fetched_at_ms: i64,
    pub cooldown_until_ms: i64,
    /// What to show while a cooldown holds and no good answer exists yet.
    pub cooldown_entry: Option<Entry>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CacheFileRef<'a> {
    entry: Option<&'a Entry>,
    fetched_at_ms: i64,
    cooldown_until_ms: i64,
    cooldown_entry: Option<&'a Entry>,
}

pub fn dir() -> PathBuf {
    creds::cache_home().join("quotum")
}

pub(crate) fn fingerprint(seed: &str) -> String {
    digest(&SHA256, seed.as_bytes())
        .as_ref()
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub(crate) fn path(provider: &str, account: &str, email: &str) -> PathBuf {
    let fp = fingerprint(&format!("{provider}\0{account}\0{email}"));
    dir().join(format!("{provider}-{fp}.json"))
}

pub(crate) fn load(path: &std::path::Path) -> Option<CacheFile> {
    let bytes = fs_safe::read_regular_bounded(path, CACHE_LIMIT).ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub(crate) fn store_ref(
    path: &std::path::Path,
    entry: Option<&Entry>,
    fetched_at_ms: i64,
    cooldown_until_ms: i64,
    cooldown_entry: Option<&Entry>,
) -> Result<()> {
    let file = CacheFileRef {
        entry,
        fetched_at_ms,
        cooldown_until_ms,
        cooldown_entry,
    };
    fs_safe::write_atomic_private(path, &serde_json::to_vec(&file)?)
}

/// A stale answer must not show a window as full after it has reset.
pub(crate) fn reset_elapsed_windows(entry: &mut Entry, now_secs: i64) {
    for window in &mut entry.limits {
        if parse_rfc3339_to_epoch_secs(&window.resets_at).is_some_and(|t| t <= now_secs) {
            window.percent = 0.0;
            window.resets_at = String::new();
            window.ticks.clear();
        }
    }
}
