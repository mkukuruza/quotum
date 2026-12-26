//! Omarchy's own account registry, and the two actions on it: switch, launch.

use crate::creds;
use crate::error::{QuotumError, Result};
use crate::model::Account;
use crate::model::safe_id;
use crate::process;
use serde_json::Value;
use std::path::PathBuf;
use std::process::Command;

pub(crate) fn root() -> PathBuf {
    creds::state_home().join("omarchy/agents/accounts")
}

pub(crate) struct Registry {
    pub active: String,
    pub seated: String,
    pub accounts: Vec<Account>,
}

fn text(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

pub(crate) fn load(provider: &str) -> Option<Registry> {
    let doc = creds::read_json(&root().join(format!("{provider}.json")))?;
    let accounts: Vec<Account> = doc
        .get("accounts")?
        .as_array()?
        .iter()
        .filter_map(|a| {
            let id = text(a, "id");
            safe_id(&id).then(|| Account {
                label: Some(text(a, "label"))
                    .filter(|l| !l.is_empty())
                    .unwrap_or(id.clone()),
                email: text(a, "email"),
                plan: text(a, "plan"),
                primary: a.get("primary").and_then(Value::as_bool).unwrap_or(false),
                id,
                ..Account::default()
            })
        })
        .collect();
    (!accounts.is_empty()).then(|| Registry {
        active: text(&doc, "active"),
        seated: text(&doc, "seated"),
        accounts,
    })
}

/// Accounts of `provider` with the home each one's login lives in.
/// `default_home` is where the single, primary login sits (`~/.codex`).
/// Claude seats the active login in the default home; the primary then
/// waits in `.primary`.
pub(crate) fn accounts_for(provider: &str, default_home: PathBuf) -> Vec<Account> {
    let Some(registry) = load(provider) else {
        return default_home
            .exists()
            .then(|| Account {
                home: Some(default_home),
                ..Account::single()
            })
            .into_iter()
            .collect();
    };
    let base = root().join(provider);
    let seats = provider == "claude";
    registry
        .accounts
        .into_iter()
        .map(|mut a| {
            a.home = Some(if seats && a.id == registry.seated {
                default_home.clone()
            } else if a.primary {
                if seats {
                    base.join(".primary")
                } else {
                    default_home.clone()
                }
            } else {
                base.join(&a.id)
            });
            a.active = a.id == registry.active;
            a
        })
        .collect()
}

pub fn switch(provider: &str, account: &str) -> Result<()> {
    if !matches!(provider, "claude" | "codex" | "grok") || !safe_id(account) {
        return Err(QuotumError::Config(
            "cannot switch that provider or account",
        ));
    }
    let Some(bin) = process::find_binary("omarchy-agent-account-use", &[]) else {
        return Err(QuotumError::Command(
            "account switching requires omarchy-agent-account-use",
        ));
    };
    let out = process::run(
        Command::new(bin).args([provider, account]),
        std::time::Duration::from_secs(60),
    )?;
    out.success
        .then_some(())
        .ok_or(QuotumError::Command("omarchy-agent-account-use failed"))
}
