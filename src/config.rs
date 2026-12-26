//! Optional `~/.config/quotum/config.json`. No file means defaults.

use crate::creds;
use crate::error::{QuotumError, Result};
use crate::fs_safe;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::PathBuf;

const CONFIG_LIMIT: usize = 64 * 1024;
const DEFAULT_INTERVAL: u64 = 300;
const DEFAULT_STAGGER_MS: u64 = 250;

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct AccountConfig {
    pub enabled: Option<bool>,
    pub interval_sec: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct ProviderConfig {
    pub enabled: Option<bool>,
    pub interval_sec: Option<u64>,
    pub stagger_ms: Option<u64>,
    pub account_order: Vec<String>,
    /// Extra arguments when quotum starts this provider's agent.
    pub launch_args: Vec<String>,
    pub accounts: BTreeMap<String, AccountConfig>,
}

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default)]
pub struct CustomWindow {
    pub label: String,
    pub percent_pointer: String,
    pub resets_pointer: String,
    /// 1.0 when the API reports 0..1, 100.0 when it reports percents.
    pub percent_scale: Option<f64>,
}

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default)]
pub struct CustomBalance {
    pub remaining_pointer: String,
    pub currency: String,
}

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default)]
pub struct CustomProvider {
    pub id: String,
    pub name: String,
    pub url: String,
    pub auth_env: String,
    pub auth_header: Option<String>,
    pub auth_prefix: Option<String>,
    pub plan_pointer: String,
    pub windows: Vec<CustomWindow>,
    pub balance: Option<CustomBalance>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Config {
    pub default_interval_sec: Option<u64>,
    pub default_stagger_ms: Option<u64>,
    pub order: Vec<String>,
    pub providers: BTreeMap<String, ProviderConfig>,
    pub custom: Vec<CustomProvider>,
}

pub(crate) fn path() -> PathBuf {
    creds::config_home().join("quotum/config.json")
}

impl Config {
    pub fn load() -> Result<Self> {
        let path = path();
        match fs_safe::read_regular_bounded(&path, CONFIG_LIMIT) {
            Ok(bytes) => Self::parse(&bytes),
            Err(QuotumError::Io { source, .. })
                if source.kind() == std::io::ErrorKind::NotFound =>
            {
                Ok(Self::default())
            }
            Err(e) => Err(e),
        }
    }

    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let config: Self = serde_json::from_slice(bytes)?;
        for custom in &config.custom {
            let id_ok = !custom.id.is_empty()
                && custom
                    .id
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
            if !id_ok {
                return Err(QuotumError::Config(
                    "custom id must be lowercase a-z, 0-9, -",
                ));
            }
            if custom.url.is_empty() || custom.windows.is_empty() && custom.balance.is_none() {
                return Err(QuotumError::Config(
                    "custom provider needs url and a window or balance",
                ));
            }
        }
        Ok(config)
    }

    pub(crate) fn provider_enabled(&self, provider: &str) -> bool {
        self.providers
            .get(provider)
            .and_then(|p| p.enabled)
            .unwrap_or(true)
    }

    pub fn account_enabled(&self, provider: &str, account: &str) -> bool {
        self.providers
            .get(provider)
            .and_then(|p| p.accounts.get(account))
            .and_then(|a| a.enabled)
            .unwrap_or(true)
    }

    pub fn interval_sec(&self, provider: &str, account: &str) -> u64 {
        let from_account = self
            .providers
            .get(provider)
            .and_then(|p| p.accounts.get(account))
            .and_then(|a| a.interval_sec);
        let from_provider = self.providers.get(provider).and_then(|p| p.interval_sec);
        from_account
            .or(from_provider)
            .or(self.default_interval_sec)
            .unwrap_or(DEFAULT_INTERVAL)
            .clamp(30, 3600)
    }

    pub(crate) fn stagger_ms(&self, provider: &str) -> u64 {
        self.providers
            .get(provider)
            .and_then(|p| p.stagger_ms)
            .or(self.default_stagger_ms)
            .unwrap_or(DEFAULT_STAGGER_MS)
            .min(10_000)
    }

    pub(crate) fn launch_args(&self, provider: &str) -> &[String] {
        self.providers
            .get(provider)
            .map_or(&[][..], |p| p.launch_args.as_slice())
    }

    pub(crate) fn account_order(&self, provider: &str) -> &[String] {
        self.providers
            .get(provider)
            .map_or(&[][..], |p| p.account_order.as_slice())
    }
}
