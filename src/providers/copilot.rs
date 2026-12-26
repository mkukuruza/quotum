//! GitHub Copilot: monthly AI credits allowance via GitHub's quota endpoint.
//!
//! Only activates when `COPILOT_QUOTA_TOKEN` is set or the Copilot CLI home
//! directory exists (`$COPILOT_HOME` or `~/.copilot`), so machines signed into
//! `gh` without Copilot never show a phantom row.

use super::{
    Account, Ctx, Failure, FetchResult, Fetched, Provider, finite_number, http_failure,
    transport_failure,
};
use crate::creds;
use crate::model::{LimitWindow, clamp01};
use crate::process;
use crate::time::reset_text;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

const HOST: &str = "api.github.com";
const QUOTA_URL: &str = "https://api.github.com/copilot_internal/user";

pub(crate) struct Copilot;

fn copilot_home() -> PathBuf {
    creds::env_nonempty("COPILOT_HOME")
        .map_or_else(|| creds::home().join(".copilot"), PathBuf::from)
}

fn env_token() -> Option<String> {
    ["COPILOT_QUOTA_TOKEN", "GH_TOKEN", "GITHUB_TOKEN"]
        .iter()
        .find_map(|name| creds::env_nonempty(name))
}

/// Active GitHub.com login written by the Copilot CLI in `config.json`.
/// Copilot CLI writes `//` comment lines above the JSON object.
pub(crate) fn parse_cli_config_user(raw: &str) -> Option<(String, String)> {
    let stripped: String = raw
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    let doc: Value = serde_json::from_str(&stripped).ok()?;
    let user = doc.get("lastLoggedInUser")?;
    let host = user.get("host").and_then(Value::as_str)?.trim();
    if !matches!(host, "https://github.com" | "github.com") {
        return None;
    }
    let login = user.get("login").and_then(Value::as_str)?.trim();
    if login.is_empty() || login.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    Some((host.to_string(), login.to_string()))
}

fn cli_account(home: &Path) -> Option<(String, String)> {
    let bytes = crate::fs_safe::read_regular_bounded(&home.join("config.json"), 128 * 1024).ok()?;
    let text = std::str::from_utf8(&bytes).ok()?;
    parse_cli_config_user(text)
}

fn gh_hosts_user() -> Option<String> {
    let config_dir = creds::env_nonempty("GH_CONFIG_DIR")
        .map_or_else(|| creds::config_home().join("gh"), PathBuf::from);
    let bytes =
        crate::fs_safe::read_regular_bounded(&config_dir.join("hosts.yml"), 64 * 1024).ok()?;
    let text = std::str::from_utf8(&bytes).ok()?;
    let mut in_host = false;
    let mut child_indent: Option<usize> = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = line.len() - line.trim_start_matches(' ').len();
        if indent == 0 {
            in_host = trimmed == "github.com:";
            child_indent = None;
            continue;
        }
        if !in_host {
            continue;
        }
        let expected = *child_indent.get_or_insert(indent);
        if indent == expected
            && let Some(rest) = trimmed.strip_prefix("user:")
        {
            let user = rest.trim().trim_matches(|c| c == '\'' || c == '"');
            if !user.is_empty() {
                return Some(user.to_string());
            }
        }
    }
    None
}

fn gh_token() -> Option<String> {
    let exe = process::find_binary("gh", &[])?;
    let mut command = Command::new(exe);
    // Explicitly pin --hostname so GH_HOST never sends an Enterprise token to api.github.com.
    command.args(["auth", "token", "--hostname", "github.com"]);
    let out = process::run(&mut command, Duration::from_secs(5)).ok()?;
    if !out.success {
        return None;
    }
    String::from_utf8(out.stdout)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && s.bytes().all(|b| (0x21..=0x7E).contains(&b)))
}

fn plan_label(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "individual" => "Pro",
        "individual_pro" => "Pro+",
        "business" => "Business",
        "enterprise" => "Enterprise",
        "free" => "Free",
        "max" => "Max",
        _ => "",
    }
}

fn format_credits(value: f64) -> String {
    if (value - value.round()).abs() < 0.005 {
        format!("{:.0}", value.round())
    } else {
        let s = format!("{value:.2}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

pub(crate) fn parse_quota(payload: &Value) -> Option<Fetched> {
    let plan = payload
        .get("copilot_plan")
        .and_then(Value::as_str)
        .map(plan_label)
        .unwrap_or_default()
        .to_string();
    let snapshots = payload.get("quota_snapshots")?;
    let snapshot = snapshots
        .get("premium_interactions")
        .or_else(|| snapshots.get("chat"))?;
    let unlimited = snapshot.get("unlimited").and_then(Value::as_bool) == Some(true);
    if unlimited {
        return Some(Fetched {
            plan,
            status_text: "Unlimited".into(),
            ..Fetched::default()
        });
    }
    let entitlement = finite_number(snapshot.get("entitlement")).filter(|v| *v > 0.0)?;
    let used = finite_number(snapshot.get("credits_used"))
        .filter(|v| *v >= 0.0)
        .or_else(|| {
            let remaining = finite_number(snapshot.get("remaining"))
                .or_else(|| finite_number(snapshot.get("quota_remaining")))?;
            Some((entitlement - remaining).max(0.0))
        })
        .or_else(|| {
            let pct_rem = finite_number(snapshot.get("percent_remaining"))?;
            Some(entitlement * (100.0 - pct_rem).max(0.0) / 100.0)
        })?;
    let reset = reset_text(payload.get("quota_reset_date_utc"));
    let mut window = LimitWindow::new("Monthly", clamp01(used / entitlement), reset);
    window.used_label = format!(
        "{} / {} credits",
        format_credits(used),
        format_credits(entitlement)
    );
    Some(Fetched {
        plan,
        limits: vec![window],
        ..Fetched::default()
    })
}

fn resolve_credential(home: &Path) -> (Option<String>, String) {
    if let Some(tok) = env_token() {
        return (Some(tok), String::new());
    }
    if let Some((host, login)) = cli_account(home) {
        let username = format!("{host}:{login}");
        if let Some(tok) =
            creds::secret_tool_lookup(&["service", "copilot-cli", "username", &username])
        {
            return (Some(tok), login);
        }
    }
    let user = gh_hosts_user().unwrap_or_default();
    (gh_token(), user)
}

impl Provider for Copilot {
    fn id(&self) -> String {
        "copilot".into()
    }
    fn name(&self) -> String {
        "GitHub Copilot".into()
    }
    fn accounts(&self) -> Vec<Account> {
        let active =
            creds::env_nonempty("COPILOT_QUOTA_TOKEN").is_some() || copilot_home().is_dir();
        active.then(Account::single).into_iter().collect()
    }
    fn fetch(&self, ctx: &Ctx, _account: &Account) -> FetchResult {
        let home = copilot_home();
        let (Some(token), login) = resolve_credential(&home) else {
            return Err(Failure::auth(
                "Run `copilot login` or `gh auth login`, or set COPILOT_QUOTA_TOKEN.",
            ));
        };
        let bearer = format!("Bearer {token}");
        let answer = ctx
            .http
            .get(
                QUOTA_URL,
                &[HOST],
                &[("Authorization", &bearer), ("Accept", "application/json")],
            )
            .map_err(|e| {
                if e.is_transport() {
                    transport_failure("GitHub Copilot")
                } else {
                    Failure::unavailable("GitHub Copilot", &e.to_string())
                }
            })?;
        let body = match (answer.status, answer.json) {
            (200..=299, Some(json)) => json,
            (200..=299, None) => {
                return Err(Failure::unavailable(
                    "GitHub Copilot",
                    "The quota response was not JSON.",
                ));
            }
            (status, _) => return Err(http_failure("GitHub Copilot", status)),
        };
        let mut fetched = parse_quota(&body).ok_or_else(|| {
            Failure::unavailable(
                "GitHub Copilot",
                "No readable quota snapshot in GitHub's response.",
            )
        })?;
        if !login.is_empty() {
            fetched.email = login;
        }
        Ok(fetched)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn cli_config_strips_comments_and_blocks_enterprise_hosts() {
        let raw = "// generated by copilot\n{\"lastLoggedInUser\":{\"host\":\"https://github.com\",\"login\":\"octocat\"}}";
        assert_eq!(
            parse_cli_config_user(raw),
            Some(("https://github.com".into(), "octocat".into()))
        );
        let ghe = r#"{"lastLoggedInUser":{"host":"https://corp.ghe.com","login":"octocat"}}"#;
        assert_eq!(parse_cli_config_user(ghe), None);
        let bad_login = r#"{"lastLoggedInUser":{"host":"https://github.com","login":"bad user"}}"#;
        assert_eq!(parse_cli_config_user(bad_login), None);
    }

    #[test]
    fn parse_quota_handles_fractional_remaining_and_unlimited() {
        let payload = json!({
            "copilot_plan": "individual_pro",
            "quota_reset_date_utc": "2027-01-01T00:00:00Z",
            "quota_snapshots": {
                "premium_interactions": {
                    "entitlement": 300,
                    "quota_remaining": 257.5,
                    "unlimited": false
                }
            }
        });
        let fetched = parse_quota(&payload).unwrap();
        assert_eq!(fetched.plan, "Pro+");
        assert_eq!(fetched.limits.len(), 1);
        assert!((fetched.limits[0].percent - 42.5 / 300.0).abs() < 1e-6);
        assert_eq!(fetched.limits[0].used_label, "42.5 / 300 credits");

        let free_pct = json!({
            "copilot_plan": "free",
            "quota_snapshots": {
                "premium_interactions": { "entitlement": 50, "percent_remaining": 80 }
            }
        });
        let fetched = parse_quota(&free_pct).unwrap();
        assert_eq!(fetched.plan, "Free");
        assert!((fetched.limits[0].percent - 0.2).abs() < 1e-6);

        let unlimited = json!({
            "copilot_plan": "enterprise",
            "quota_snapshots": { "premium_interactions": { "unlimited": true } }
        });
        let fetched = parse_quota(&unlimited).unwrap();
        assert_eq!(fetched.status_text, "Unlimited");
        assert!(fetched.limits.is_empty());
    }
}
