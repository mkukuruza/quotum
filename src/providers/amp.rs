//! Amp (Sourcegraph): reads quotas from the official `amp usage` CLI report.
//!
//! Only activates when the `amp` binary exists and either `AMP_API_KEY` is set
//! or Amp's `accounts.json` records an active login.

use super::{Account, Ctx, Failure, FetchResult, Fetched, Provider, transport_failure};
use crate::creds;
use crate::model::{Balance, LimitWindow, clamp01};
use crate::process;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

const MAX_OUTPUT: usize = 16 * 1024;
const UNRELATED_ENV: &[&str] = &[
    "FACTORY_API_KEY",
    "ANTHROPIC_API_KEY",
    "OPENAI_API_KEY",
    "OPENROUTER_API_KEY",
    "COMMAND_CODE_API_KEY",
    "OPENCODE_API_KEY",
    "DEEPSEEK_API_KEY",
    "ZAI_API_KEY",
    "SYNTHETIC_API_KEY",
    "COPILOT_QUOTA_TOKEN",
    "KIMI_API_KEY",
    "MINIMAX_API_KEY",
    "MISTRAL_API_KEY",
    "OLLAMA_API_KEY",
    "CURSOR_AUTH_TOKEN",
];

pub(crate) struct Amp;

fn amp_bin() -> Option<PathBuf> {
    if let Some(p) = process::find_binary("amp", &[]) {
        return Some(p);
    }
    let home = creds::home();
    [home.join(".local/bin/amp"), home.join(".amp/bin/amp")]
        .into_iter()
        .find(|candidate| candidate.is_file())
}

fn has_active_account() -> bool {
    if creds::env_nonempty("AMP_API_KEY").is_some() {
        return true;
    }
    let Some(doc) = creds::read_json(&creds::data_home().join("amp/accounts.json")) else {
        return false;
    };
    doc.get("active")
        .and_then(|v| v.as_object())
        .is_some_and(|m| {
            m.values()
                .any(|v| v.as_str().is_some_and(|s| !s.is_empty()))
        })
}

fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            let _ = chars.next();
            for seq in chars.by_ref() {
                if ('@'..='~').contains(&seq) {
                    break;
                }
            }
            continue;
        }
        out.push(c);
    }
    out.replace("**", "")
}

fn parse_number(raw: &str) -> Option<f64> {
    raw.trim()
        .trim_end_matches([',', ';', '.'])
        .trim_start_matches('$')
        .trim_end_matches(['h', '%'])
        .replace(',', "")
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v >= 0.0)
}

fn parse_pair_after(line: &str, marker: &str, sep: &str) -> Option<(f64, f64)> {
    let rest = line.split_once(marker)?.1;
    let mut parts = rest.split_whitespace();
    let left = parse_number(parts.next()?)?;
    if parts.next()? != sep {
        return None;
    }
    let total = parse_number(parts.next()?)?;
    (total > 0.0).then_some((left, total))
}

fn parse_period_reset(line: &str) -> String {
    let Some((_, rest)) = line.split_once("period ") else {
        return String::new();
    };
    let Some((_, after_to)) = rest.split_once(" to ") else {
        return String::new();
    };
    let date = after_to
        .split(|c: char| !c.is_ascii_digit() && c != '-')
        .next()
        .unwrap_or_default();
    if date.len() == 10
        && date.as_bytes().get(4) == Some(&b'-')
        && date.as_bytes().get(7) == Some(&b'-')
    {
        format!("{date}T00:00:00Z")
    } else {
        String::new()
    }
}

fn meter(label: &str, left: f64, total: f64, resets_at: String) -> LimitWindow {
    LimitWindow::new(label, clamp01(1.0 - left / total), resets_at)
}

pub(crate) fn parse_amp_usage(raw: &str) -> Option<Fetched> {
    let capped = if raw.len() > MAX_OUTPUT {
        &raw[..MAX_OUTPUT]
    } else {
        raw
    };
    let cleaned = strip_ansi(capped);
    let mut plan = String::new();
    let mut email = String::new();
    let mut limits = Vec::new();
    let mut balance = None;

    for line in cleaned.lines().map(str::trim) {
        if let Some(rest) = line.strip_prefix("Signed in as ") {
            email = rest
                .split_whitespace()
                .next()
                .unwrap_or_default()
                .to_string();
        } else if let Some(rest) = line.strip_prefix("Amp ")
            && let Some((tier, detail)) = rest.split_once(" Tier:")
        {
            plan = tier.trim().chars().take(40).collect();
            let reset = parse_period_reset(detail);
            if let Some((left, total)) = parse_pair_after(detail, "agent usage $", "of") {
                limits.push(meter("Monthly", left, total, reset.clone()));
            }
            if let Some((left, total)) = parse_pair_after(detail, "orb usage ", "of") {
                limits.push(meter("Orb hours", left, total, reset));
            }
        } else if let Some(rest) = line.strip_prefix("Amp Free:") {
            if let Some((left, total)) = parse_pair_after(rest, "", "/") {
                limits.push(meter("Amp Free", left, total, String::new()));
            } else if let Some(first) = rest.split_whitespace().next()
                && first.ends_with('%')
                && let Some(pct_left) = parse_number(first)
            {
                limits.push(meter("Amp Free", pct_left, 100.0, String::new()));
            }
            if plan.is_empty() {
                plan = "Free".into();
            }
        } else if let Some(rest) = line.strip_prefix("Individual credits: $")
            && let Some(amount_str) = rest.split_whitespace().next()
            && let Some(remaining) = parse_number(amount_str)
        {
            balance = Some(Balance {
                remaining,
                funded: 0.0,
                currency: "USD".into(),
            });
        }
    }
    if limits.is_empty() && balance.is_none() {
        return None;
    }
    Some(Fetched {
        plan,
        email,
        limits,
        balance,
        ..Fetched::default()
    })
}

impl Provider for Amp {
    fn id(&self) -> String {
        "amp".into()
    }
    fn name(&self) -> String {
        "Amp".into()
    }
    fn accounts(&self) -> Vec<Account> {
        let active = amp_bin().is_some() && has_active_account();
        active.then(Account::single).into_iter().collect()
    }
    fn fetch(&self, _ctx: &Ctx, _account: &Account) -> FetchResult {
        let Some(bin) = amp_bin() else {
            return Err(Failure::unavailable("Amp", "Amp CLI not found."));
        };
        let mut command = Command::new(bin);
        command.arg("usage").env("NO_COLOR", "1");
        for var in UNRELATED_ENV {
            command.env_remove(var);
        }
        let out = process::run(&mut command, Duration::from_secs(15))
            .map_err(|_| Failure::unavailable("Amp", "Amp CLI did not answer in time."))?;
        let text = String::from_utf8_lossy(&out.stdout);
        if text.contains("Invalid or missing API key") {
            return Err(Failure::auth("Run `amp login` to sign in again."));
        }
        if text.contains("Cannot reach Amp servers") {
            return Err(transport_failure("Amp"));
        }
        if !out.success {
            return Err(Failure::unavailable(
                "Amp",
                "`amp usage` exited with an error.",
            ));
        }
        parse_amp_usage(&text)
            .ok_or_else(|| Failure::unavailable("Amp", "Could not parse the `amp usage` report."))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn parses_paid_tier_orb_hours_and_credits() {
        let sample = "\x1b[1mSigned in as dev@example.com\x1b[0m\n\
Amp **Pro** Tier: agent usage $12.50 of $50.00 remaining, orb usage 3h of 10h, period 2026-12-01 to 2027-01-01\n\
Individual credits: $8.25 remaining\n";
        let fetched = parse_amp_usage(sample).unwrap();
        assert_eq!(fetched.email, "dev@example.com");
        assert_eq!(fetched.plan, "Pro");
        assert_eq!(fetched.limits.len(), 2);
        assert_eq!(fetched.limits[0].label, "Monthly");
        assert!((fetched.limits[0].percent - 0.75).abs() < 1e-6);
        assert_eq!(fetched.limits[0].resets_at, "2027-01-01T00:00:00Z");
        assert_eq!(fetched.limits[1].label, "Orb hours");
        assert!((fetched.limits[1].percent - 0.7).abs() < 1e-6);
        assert_eq!(fetched.balance.unwrap().remaining, 8.25);
    }
}
