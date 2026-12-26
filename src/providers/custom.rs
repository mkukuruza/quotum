//! Declarative providers from `config.json`: one HTTPS GET, values read by
//! JSON pointer. The secret comes only from a named environment variable.

use super::{
    Account, Ctx, Failure, FetchResult, Fetched, Provider, finite_number as number, http_failure,
    transport_failure,
};
use crate::config::CustomProvider;
use crate::creds;
use crate::model::{Balance, LimitWindow, clamp01, sanitize_display};
use crate::time::reset_text;
use serde_json::Value;

pub struct Custom {
    cfg: CustomProvider,
}

impl Custom {
    pub fn new(cfg: &CustomProvider) -> Self {
        Self { cfg: cfg.clone() }
    }

    fn host(&self) -> String {
        self.cfg
            .url
            .split("://")
            .nth(1)
            .and_then(|r| r.split(['/', '?']).next())
            .map(|a| a.split(':').next().unwrap_or_default().to_ascii_lowercase())
            .unwrap_or_default()
    }
}

pub(crate) fn extract(cfg: &CustomProvider, root: &Value) -> Fetched {
    let limits = cfg
        .windows
        .iter()
        .filter_map(|w| {
            let raw = number(root.pointer(&w.percent_pointer))?;
            let scale = w.percent_scale.filter(|s| *s > 0.0).unwrap_or(1.0);
            let reset = if w.resets_pointer.is_empty() {
                String::new()
            } else {
                reset_text(root.pointer(&w.resets_pointer))
            };
            Some(LimitWindow::new(&w.label, clamp01(raw / scale), reset))
        })
        .collect();
    let balance = cfg.balance.as_ref().and_then(|b| {
        Some(Balance {
            remaining: number(root.pointer(&b.remaining_pointer))?,
            funded: 0.0,
            currency: sanitize_display(&b.currency, 8),
        })
    });
    let plan = if cfg.plan_pointer.is_empty() {
        String::new()
    } else {
        root.pointer(&cfg.plan_pointer)
            .and_then(Value::as_str)
            .map(|p| sanitize_display(p, 32))
            .unwrap_or_default()
    };
    Fetched {
        plan,
        limits,
        balance,
        ..Fetched::default()
    }
}

impl Provider for Custom {
    fn id(&self) -> String {
        self.cfg.id.clone()
    }
    fn name(&self) -> String {
        sanitize_display(
            if self.cfg.name.is_empty() {
                &self.cfg.id
            } else {
                &self.cfg.name
            },
            32,
        )
    }
    fn icon(&self) -> String {
        "custom".into()
    }
    fn can_launch(&self) -> bool {
        false
    }
    fn accounts(&self) -> Vec<Account> {
        let ready =
            self.cfg.auth_env.is_empty() || creds::env_nonempty(&self.cfg.auth_env).is_some();
        ready.then(Account::single).into_iter().collect()
    }
    fn fetch(&self, ctx: &Ctx, _account: &Account) -> FetchResult {
        let name = self.name();
        let value;
        let mut headers: Vec<(&str, &str)> = vec![("Accept", "application/json")];
        let header_name = self.cfg.auth_header.as_deref().unwrap_or("Authorization");
        if !self.cfg.auth_env.is_empty() {
            let secret = creds::env_nonempty(&self.cfg.auth_env)
                .ok_or_else(|| Failure::auth("The key variable is not set."))?;
            value = format!(
                "{}{secret}",
                self.cfg.auth_prefix.as_deref().unwrap_or("Bearer ")
            );
            headers.push((header_name, &value));
        }
        let host = self.host();
        let resp = ctx
            .http
            .get(&self.cfg.url, &[host.as_str()], &headers)
            .map_err(|e| {
                if e.is_transport() {
                    transport_failure(&name)
                } else {
                    Failure::unavailable(&name, &e.to_string())
                }
            })?;
        if !(200..300).contains(&resp.status) {
            return Err(http_failure(&name, resp.status));
        }
        let root = resp
            .json
            .ok_or_else(|| Failure::unavailable(&name, "The answer was not JSON."))?;
        let fetched = extract(&self.cfg, &root);
        if fetched.limits.is_empty() && fetched.balance.is_none() {
            return Err(Failure::unavailable(
                &name,
                "No configured value was found in the answer.",
            ));
        }
        Ok(fetched)
    }
}
