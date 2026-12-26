//! Providers that need one bearer key and one GET: DeepSeek, OpenRouter,
//! Z.ai, Synthetic. Anything else with a JSON API is a `custom` entry in
//! the config instead of more code here.

use super::{
    Account, Ctx, Failure, FetchResult, Fetched, Provider, finite_number as money, http_failure,
    transport_failure,
};
use crate::creds;
use crate::http::Response;
use crate::model::{Balance, LimitWindow, clamp01};
use crate::time::reset_text;
use serde_json::Value;

type Fetcher = fn(&Ctx, &str) -> FetchResult;

struct KeyProvider {
    id: &'static str,
    name: &'static str,
    host: &'static str,
    env: &'static [&'static str],
    pi_ids: &'static [&'static str],
    fetcher: Fetcher,
}

impl KeyProvider {
    fn key(&self) -> Option<String> {
        self.env
            .iter()
            .find_map(|n| creds::env_nonempty(n))
            .or_else(|| {
                let doc = creds::pi_auth_json()?;
                self.pi_ids
                    .iter()
                    .find_map(|id| doc.get(*id).and_then(creds::secret_in_entry))
            })
            .or_else(|| {
                creds::pi_model_keys(self.pi_ids, self.host)
                    .into_iter()
                    .next()
            })
    }
}

impl KeyProvider {
    /// Whether a key is named anywhere; nothing is resolved or run.
    fn has_key(&self) -> bool {
        self.env.iter().any(|n| creds::env_nonempty(n).is_some())
            || creds::pi_auth_json().is_some_and(|doc| {
                self.pi_ids
                    .iter()
                    .any(|id| doc.get(*id).is_some_and(creds::has_secret_in_entry))
            })
            || creds::has_pi_model_keys(self.pi_ids, self.host)
    }
}

impl Provider for KeyProvider {
    fn id(&self) -> String {
        self.id.into()
    }
    fn name(&self) -> String {
        self.name.into()
    }
    fn can_launch(&self) -> bool {
        false
    }
    fn accounts(&self) -> Vec<Account> {
        self.has_key().then(Account::single).into_iter().collect()
    }
    fn fetch(&self, ctx: &Ctx, _account: &Account) -> FetchResult {
        let key = self.key().ok_or_else(|| Failure::auth("No saved key."))?;
        (self.fetcher)(ctx, &key)
    }
}

fn get(ctx: &Ctx, name: &str, host: &str, url: &str, key: &str) -> Result<Response, Failure> {
    let bearer = format!("Bearer {key}");
    ctx.http
        .get(
            url,
            &[host],
            &[("Authorization", &bearer), ("Accept", "application/json")],
        )
        .map_err(|e| {
            if e.is_transport() {
                transport_failure(name)
            } else {
                Failure::unavailable(name, &e.to_string())
            }
        })
}

fn ok_json(name: &str, answer: Response) -> Result<Value, Failure> {
    match (answer.status, answer.json) {
        (200..=299, Some(json)) => Ok(json),
        (200..=299, None) => Err(Failure::unavailable(name, "The answer was not JSON.")),
        (status, _) => Err(http_failure(name, status)),
    }
}

pub(crate) fn parse_deepseek(root: &Value) -> Option<(Balance, bool)> {
    let infos = root.get("balance_infos")?.as_array()?;
    let readable: Vec<(f64, &Value)> = infos
        .iter()
        .filter_map(|i| Some((money(i.get("total_balance"))?, i)))
        .collect();
    let (remaining, info) = readable
        .iter()
        .find(|(r, _)| *r > 0.0)
        .or_else(|| readable.first())?;
    let currency = info
        .get("currency")
        .and_then(Value::as_str)
        .unwrap_or("CNY")
        .to_string();
    let available =
        root.get("is_available").and_then(Value::as_bool) != Some(false) && *remaining > 0.0;
    Some((
        Balance {
            remaining: if *remaining > 0.0 { *remaining } else { 0.0 },
            funded: 0.0,
            currency,
        },
        available,
    ))
}

fn deepseek(ctx: &Ctx, key: &str) -> FetchResult {
    let body = ok_json(
        "DeepSeek",
        get(
            ctx,
            "DeepSeek",
            "api.deepseek.com",
            "https://api.deepseek.com/user/balance",
            key,
        )?,
    )?;
    let (balance, available) = parse_deepseek(&body).ok_or_else(|| {
        Failure::unavailable("DeepSeek", "The balance response had an unexpected shape.")
    })?;
    Ok(Fetched {
        balance: Some(balance),
        status_text: if available {
            String::new()
        } else {
            "Out of credits".into()
        },
        ..Fetched::default()
    })
}

fn openrouter(ctx: &Ctx, key: &str) -> FetchResult {
    const HOST: &str = "openrouter.ai";
    let credits = get(
        ctx,
        "OpenRouter",
        HOST,
        "https://openrouter.ai/api/v1/credits",
        key,
    )?;
    if credits.status == 403 {
        // An inference key may not read the ledger, but its own limit is public to it.
        let body = ok_json(
            "OpenRouter",
            get(
                ctx,
                "OpenRouter",
                HOST,
                "https://openrouter.ai/api/v1/key",
                key,
            )?,
        )?;
        let data = body
            .get("data")
            .ok_or_else(|| Failure::unavailable("OpenRouter", "No key data."))?;
        let limits = match (money(data.get("limit")), money(data.get("limit_remaining"))) {
            (Some(limit), Some(left)) if limit > 0.0 => {
                vec![LimitWindow::new(
                    "Key limit",
                    (limit - left.clamp(0.0, limit)) / limit,
                    String::new(),
                )]
            }
            _ => Vec::new(),
        };
        return Ok(Fetched {
            limits,
            ..Fetched::default()
        });
    }
    let body = ok_json("OpenRouter", credits)?;
    let data = body.get("data");
    let (Some(total), Some(used)) = (
        money(data.and_then(|d| d.get("total_credits"))),
        money(data.and_then(|d| d.get("total_usage"))),
    ) else {
        return Err(Failure::unavailable(
            "OpenRouter",
            "The credits response had an unexpected shape.",
        ));
    };
    Ok(Fetched {
        balance: Some(Balance {
            remaining: (total - used).max(0.0),
            funded: total,
            currency: "USD".into(),
        }),
        ..Fetched::default()
    })
}

pub(crate) fn parse_zai(root: &Value) -> Option<(Vec<LimitWindow>, String)> {
    let data = root.get("data")?;
    let mut rows = Vec::new();
    for item in data.get("limits")?.as_array()? {
        if !matches!(
            item.get("type").and_then(Value::as_str),
            Some("CREDIT_LIMIT" | "TOKENS_LIMIT")
        ) {
            continue;
        }
        let label = match (
            item.get("unit").and_then(Value::as_i64),
            item.get("number").and_then(Value::as_i64),
        ) {
            (Some(3), Some(5)) => "Session (5-hour)",
            (Some(6), Some(1)) => "Weekly (7-day)",
            _ => continue,
        };
        let Some(pct) = item.get("percentage").and_then(Value::as_f64) else {
            continue;
        };
        let reset = reset_text(item.get("nextResetTime"));
        rows.push(LimitWindow::new(label, clamp01(pct / 100.0), reset));
    }
    let level = data
        .get("level")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    let mut letters = level.chars();
    let plan = letters.next().map_or(String::new(), |c| {
        c.to_uppercase().collect::<String>() + &letters.as_str().to_lowercase()
    });
    (!rows.is_empty()).then_some((rows, plan))
}

fn zai(ctx: &Ctx, key: &str) -> FetchResult {
    let body = ok_json(
        "Z.ai",
        get(
            ctx,
            "Z.ai",
            "api.z.ai",
            "https://api.z.ai/api/monitor/usage/quota/limit",
            key,
        )?,
    )?;
    let (limits, plan) = parse_zai(&body)
        .ok_or_else(|| Failure::unavailable("Z.ai", "No Coding Plan windows on this key."))?;
    Ok(Fetched {
        plan,
        limits,
        ..Fetched::default()
    })
}

pub(crate) fn parse_synthetic(root: &Value) -> Vec<LimitWindow> {
    let mut rows = Vec::new();
    let rolling = root.get("rollingFiveHourLimit");
    if let (Some(left), Some(max)) = (
        money(rolling.and_then(|r| r.get("remaining"))),
        money(rolling.and_then(|r| r.get("max"))),
    ) {
        let limited = rolling
            .and_then(|r| r.get("limited"))
            .and_then(Value::as_bool)
            == Some(true);
        let used = if limited {
            1.0
        } else if max > 0.0 {
            1.0 - left / max
        } else {
            0.0
        };
        rows.push(LimitWindow::new("Session (5-hour)", used, String::new()));
    }
    if let Some(left) = money(root.pointer("/weeklyTokenLimit/percentRemaining")) {
        rows.push(LimitWindow::new(
            "Weekly (7-day)",
            1.0 - left / 100.0,
            String::new(),
        ));
    }
    rows
}

fn synthetic(ctx: &Ctx, key: &str) -> FetchResult {
    let body = ok_json(
        "Synthetic",
        get(
            ctx,
            "Synthetic",
            "api.synthetic.new",
            "https://api.synthetic.new/v2/quotas",
            key,
        )?,
    )?;
    let limits = parse_synthetic(&body);
    if limits.is_empty() {
        return Err(Failure::unavailable(
            "Synthetic",
            "No quota windows in the answer.",
        ));
    }
    Ok(Fetched {
        limits,
        ..Fetched::default()
    })
}

pub(crate) fn all() -> Vec<Box<dyn Provider>> {
    vec![
        Box::new(KeyProvider {
            id: "deepseek",
            name: "DeepSeek",
            host: "api.deepseek.com",
            env: &["DEEPSEEK_API_KEY"],
            pi_ids: &["deepseek"],
            fetcher: deepseek,
        }),
        Box::new(KeyProvider {
            id: "openrouter",
            name: "OpenRouter",
            host: "openrouter.ai",
            env: &["OPENROUTER_API_KEY"],
            pi_ids: &["openrouter"],
            fetcher: openrouter,
        }),
        Box::new(KeyProvider {
            id: "zai",
            name: "Z.ai",
            host: "api.z.ai",
            env: &["ZAI_API_KEY", "ZHIPU_API_KEY"],
            pi_ids: &["zai", "zai-coding-cn"],
            fetcher: zai,
        }),
        Box::new(KeyProvider {
            id: "synthetic",
            name: "Synthetic",
            host: "api.synthetic.new",
            env: &["SYNTHETIC_API_KEY"],
            pi_ids: &["synthetic"],
            fetcher: synthetic,
        }),
    ]
}
