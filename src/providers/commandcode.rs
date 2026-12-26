//! Command Code: spend windows in dollars, and the credit ledger.
//!
//! The key is whatever the machine's Command Code CLI or pi already holds,
//! only read. Three calls like the CLI's `/usage`: `whoami` (best effort),
//! the credit ledger with the 5-hour and weekly windows, the subscription.

use super::{
    Account, Ctx, Failure, FetchResult, Fetched, Provider, http_failure, transport_failure,
};
use crate::creds;
use crate::model::{Balance, LimitWindow, clamp01};
use crate::time::{format_rfc3339_utc, parse_epoch_flexible, reset_text};
use serde_json::Value;

const HOST: &str = "api.commandcode.ai";
const BASE: &str = "https://api.commandcode.ai";

pub(crate) struct CommandCode;

/// Monthly credits (USD) and display label per plan when the API omits its allowance.
const PLANS: &[(&str, &str, f64)] = &[
    ("individual-go", "Go", 10.0),
    ("individual-goat", "GOAT", 70.0),
    ("individual-pro", "Pro", 30.0),
    ("individual-pro-v1", "Pro", 80.0),
    ("individual-provider", "Provider", 15.0),
    ("individual-max", "Max", 150.0),
    ("individual-ultra", "Ultra", 300.0),
    ("teams-pro", "Teams Pro", 40.0),
];

fn plan_meta(id: &str) -> Option<(&'static str, f64)> {
    PLANS
        .iter()
        .find(|(k, _, _)| *k == id)
        .map(|(_, label, credits)| (*label, *credits))
}

fn keys() -> Vec<String> {
    let mut out: Vec<String> = ["COMMAND_CODE_API_KEY", "COMMANDCODE_API_KEY"]
        .iter()
        .filter_map(|n| creds::env_nonempty(n))
        .collect();
    let candidates = [creds::home().join(".commandcode/auth.json")];
    for path in candidates {
        if let Some(doc) = creds::read_json(&path) {
            let direct = ["commandcode", "command-code"]
                .iter()
                .filter_map(|k| doc.get(*k))
                .chain(doc.get("apiKey"))
                .find_map(creds::secret_in_entry);
            out.extend(direct);
        }
    }
    if let Some(doc) = creds::pi_auth_json() {
        out.extend(
            ["commandcode", "command-code"]
                .iter()
                .filter_map(|k| doc.get(*k))
                .find_map(creds::secret_in_entry),
        );
    }
    out.extend(creds::pi_model_keys(&["commandcode", "command-code"], HOST));
    out.dedup();
    out
}

/// Whether any key is named anywhere; nothing is resolved or run.
fn has_keys() -> bool {
    if ["COMMAND_CODE_API_KEY", "COMMANDCODE_API_KEY"]
        .iter()
        .any(|n| creds::env_nonempty(n).is_some())
    {
        return true;
    }
    let ids = ["commandcode", "command-code"];
    let in_doc = |doc: &Value| {
        ids.iter()
            .filter_map(|k| doc.get(*k))
            .chain(doc.get("apiKey"))
            .any(creds::has_secret_in_entry)
    };
    creds::read_json(&creds::home().join(".commandcode/auth.json")).is_some_and(|d| in_doc(&d))
        || creds::pi_auth_json().is_some_and(|d| in_doc(&d))
        || creds::has_pi_model_keys(&ids, HOST)
}

fn money(value: Option<&Value>) -> Option<f64> {
    value?.as_f64().filter(|v| v.is_finite() && *v >= 0.0)
}

fn spend_window(label: &str, node: Option<&Value>) -> Option<LimitWindow> {
    let node = node?.as_object()?;
    let (used, cap) = (money(node.get("used"))?, money(node.get("cap"))?);
    if used == 0.0 && cap == 0.0 {
        return None; // the CLI's mark for an uncapped account
    }
    let share = if cap > 0.0 { used / cap } else { 1.0 };
    let mut window = LimitWindow::new(label, clamp01(share), reset_text(node.get("resetAt")));
    window.used_label = format!("${used:.2} / ${cap:.0}");
    Some(window)
}

pub struct Ledger {
    pub windows: Vec<LimitWindow>,
    pub monthly_left: Option<f64>,
    pub extra: f64,
    pub allocation: Option<f64>,
}

pub fn parse_credits(root: &Value) -> Option<Ledger> {
    if root.get("error").is_some() || !root.is_object() {
        return None;
    }
    let ledger = root.get("credits").and_then(Value::as_object);
    let limits = root
        .get("windowLimits")
        .or_else(|| ledger.and_then(|l| l.get("windowLimits")));
    let windows: Vec<LimitWindow> = [
        ("fiveHour", "Session (5-hour)"),
        ("weekly", "Weekly (7-day)"),
    ]
    .iter()
    .filter_map(|(key, label)| spend_window(label, limits.and_then(|l| l.get(*key))))
    .collect();
    if windows.is_empty() && ledger.is_none() {
        return None;
    }
    let pool = |key: &str| ledger.and_then(|l| money(l.get(key)));
    let allocation = ledger
        .and_then(|l| {
            money(l.get("monthlyAllocation")).or_else(|| money(l.get("monthlyCreditsGranted")))
        })
        .or_else(|| money(root.get("monthlyCreditsGranted")));
    Some(Ledger {
        windows,
        monthly_left: pool("monthlyCredits"),
        extra: pool("purchasedCredits").unwrap_or(0.0) + pool("freeCredits").unwrap_or(0.0),
        allocation,
    })
}

impl Provider for CommandCode {
    fn id(&self) -> String {
        "commandcode".into()
    }
    fn name(&self) -> String {
        "Command Code".into()
    }
    fn accounts(&self) -> Vec<Account> {
        has_keys().then(Account::single).into_iter().collect()
    }

    fn fetch(&self, ctx: &Ctx, _account: &Account) -> FetchResult {
        let candidates = keys();
        let mut last = Failure::auth("Sign in with the Command Code CLI.");
        for key in candidates {
            let bearer = format!("Bearer {key}");
            let get = |path: &str| {
                ctx.http.get(
                    &format!("{BASE}{path}"),
                    &[HOST],
                    &[("Authorization", &bearer), ("Accept", "application/json")],
                )
            };
            let credits = match get("/alpha/billing/credits") {
                Ok(r) if (200..300).contains(&r.status) => r,
                Ok(r) => {
                    last = http_failure("Command Code", r.status);
                    continue;
                }
                Err(e) if e.is_transport() => return Err(transport_failure("Command Code")),
                Err(e) => {
                    last = Failure::unavailable("Command Code", &e.to_string());
                    continue;
                }
            };
            let Some(ledger) = credits.json.as_ref().and_then(parse_credits) else {
                last = Failure::unavailable(
                    "Command Code",
                    "The credit ledger had an unexpected shape.",
                );
                continue;
            };
            let sub = get("/alpha/billing/subscriptions")
                .ok()
                .filter(|r| (200..300).contains(&r.status))
                .and_then(|r| r.json);
            return Ok(assemble(ledger, sub.as_ref(), ctx.now_ms / 1000));
        }
        Err(last)
    }
}

pub fn assemble(ledger: Ledger, subscription: Option<&Value>, now_secs: i64) -> Fetched {
    let data = subscription.and_then(|s| s.get("data"));
    let plan_id = data
        .and_then(|d| d.get("planId"))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    let period_end = data
        .and_then(|d| d.get("currentPeriodEnd"))
        .and_then(parse_epoch_flexible)
        .filter(|end| *end > now_secs)
        .map(format_rfc3339_utc)
        .unwrap_or_default();
    let mut limits = ledger.windows;
    let meta = plan_meta(plan_id);
    let pool = ledger.allocation.or_else(|| meta.map(|(_, c)| c));
    if let (Some(pool), Some(left)) = (pool, ledger.monthly_left)
        && pool > 0.0
    {
        let spent = (pool - left).max(0.0);
        let mut month = LimitWindow::new("Monthly", spent / pool, period_end);
        month.used_label = format!("${spent:.2} / ${pool:.0}");
        limits.push(month);
    }
    let remaining = ledger.monthly_left.unwrap_or(0.0) + ledger.extra;
    let balance = (ledger.extra > 0.0 || pool.is_none()).then(|| Balance {
        remaining,
        funded: 0.0,
        currency: "USD".into(),
    });
    let plan = meta.map_or_else(|| plan_id.to_string(), |(label, _)| label.to_string());
    Fetched {
        plan,
        limits,
        balance,
        ..Fetched::default()
    }
}
