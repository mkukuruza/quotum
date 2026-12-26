// korsai-ignore-file[wide-directory]: one independent module per provider
//! Providers: what exists on this machine, and what each account reports.

pub mod amp;
pub mod antigravity;
pub mod api_providers;
pub mod claude;
pub mod codex;
pub mod commandcode;
pub mod copilot;
pub mod cursor;
pub mod custom;
pub mod droid;
pub mod grok;
pub mod kimi;
pub mod minimax;
pub mod ollama;
pub mod opencode;
pub mod vibe;

use crate::config::Config;
use crate::http::Http;
use crate::model::{Balance, EntryStatus, LimitWindow};
use serde_json::Value;

pub struct Ctx<'a> {
    pub http: &'a Http,
    pub now_ms: i64,
}

pub use crate::model::Account;

#[derive(Debug, Default)]
pub struct Fetched {
    pub plan: String,
    pub email: String,
    pub limits: Vec<LimitWindow>,
    pub balance: Option<Balance>,
    pub status_text: String,
    pub help_text: String,
}

#[derive(Debug)]
pub struct Failure {
    pub status: EntryStatus,
    pub text: String,
    pub help: String,
    /// Seconds nobody should ask again (rate limits, a plan that is not there).
    pub cooldown_secs: u64,
}

impl Failure {
    pub fn new(status: EntryStatus, text: &str, help: &str) -> Self {
        Self {
            status,
            text: text.into(),
            help: help.into(),
            cooldown_secs: 0,
        }
    }
    pub fn cooldown(mut self, secs: u64) -> Self {
        self.cooldown_secs = secs;
        self
    }
    pub(crate) fn auth(help: &str) -> Self {
        Self::new(EntryStatus::AuthRequired, "Sign-in required", help)
    }
    pub fn unavailable(name: &str, help: &str) -> Self {
        Self::new(
            EntryStatus::Unavailable,
            &format!("{name} limits unavailable"),
            help,
        )
    }
}

pub type FetchResult = std::result::Result<Fetched, Failure>;

pub trait Provider: Sync {
    fn id(&self) -> String;
    fn name(&self) -> String;
    fn icon(&self) -> String {
        self.id()
    }
    /// Empty when the machine has nothing of this provider: it stays hidden.
    fn accounts(&self) -> Vec<Account>;
    fn fetch(&self, ctx: &Ctx, account: &Account) -> FetchResult;
    fn can_launch(&self) -> bool {
        true
    }
    /// Accounts the user can move between with `omarchy-agent-account-use`.
    fn switchable(&self) -> bool {
        false
    }
}

pub fn all(config: &Config) -> Vec<Box<dyn Provider>> {
    let mut list: Vec<Box<dyn Provider>> = vec![
        Box::new(claude::Claude),
        Box::new(codex::Codex),
        Box::new(antigravity::Antigravity),
        Box::new(copilot::Copilot),
        Box::new(cursor::Cursor),
        Box::new(grok::Grok),
        Box::new(droid::Droid),
        Box::new(opencode::OpenCode),
        Box::new(commandcode::CommandCode),
        Box::new(kimi::Kimi),
        Box::new(minimax::MiniMax),
        Box::new(vibe::Vibe),
        Box::new(ollama::Ollama),
        Box::new(amp::Amp),
    ];
    list.extend(api_providers::all());
    for custom in &config.custom {
        list.push(Box::new(custom::Custom::new(custom)));
    }
    list
}

/// Failure for an HTTP answer that is not a success.
pub(crate) fn http_failure(name: &str, status: u16) -> Failure {
    match status {
        401 | 403 => Failure::auth(&format!("{name} refused the saved sign-in.")).cooldown(300),
        429 => Failure::new(
            EntryStatus::Paused,
            "Limits paused",
            &format!("{name} is rate limiting checks; the last numbers stay."),
        )
        .cooldown(300),
        _ => Failure::unavailable(name, &format!("{name} answered HTTP {status}.")),
    }
}

pub(crate) fn finite_number(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
    .filter(|v| v.is_finite())
}

pub(crate) fn transport_failure(name: &str) -> Failure {
    Failure::unavailable(name, &format!("Could not reach {name}. Retrying shortly."))
}
