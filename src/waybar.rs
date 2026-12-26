//! Waybar `custom/*` JSON output with Pango-escaped tooltip text.

use crate::model::{Entry, EntryStatus, Report};
use crate::time::parse_rfc3339_to_epoch_secs;
use serde::Serialize;

const GLYPH: &str = "\u{F16A3}";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WaybarOutput {
    pub text: String,
    pub tooltip: String,
    pub percentage: u32,
    pub class: &'static str,
}

fn escape_pango(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(c),
        }
    }
    out
}

fn is_live(entry: &Entry) -> bool {
    matches!(entry.status, EntryStatus::Ok | EntryStatus::Stale)
}

fn format_countdown(iso: &str, now_secs: i64) -> String {
    let Some(target) = parse_rfc3339_to_epoch_secs(iso) else {
        return String::new();
    };
    let rem = target - now_secs;
    if rem <= 0 {
        return String::new();
    }
    let minutes = (rem / 60).max(1);
    let hours = minutes / 60;
    let days = hours / 24;
    if days > 0 {
        format!("{days}d {}h", hours % 24)
    } else if hours > 0 {
        format!("{hours}h {}m", minutes % 60)
    } else {
        format!("{minutes}m")
    }
}

fn currency_symbol(code: &str) -> Option<&'static str> {
    match code {
        "USD" => Some("$"),
        "CNY" => Some("¥"),
        "EUR" => Some("€"),
        "GBP" => Some("£"),
        _ => None,
    }
}

pub fn format(report: &Report, now_ms: i64) -> WaybarOutput {
    let now_secs = now_ms / 1000;
    let mut top_pct: Option<f64> = None;
    let mut alarming = false;
    let mut lines = Vec::new();

    for e in &report.entries {
        if e.active && is_live(e) {
            for lim in &e.limits {
                let p = lim.percent;
                top_pct = Some(top_pct.map_or(p, |cur| cur.max(p)));
                if p >= 0.9 {
                    alarming = true;
                }
            }
            if let Some(bal) = &e.balance
                && bal.funded > 0.0
                && bal.remaining / bal.funded <= 0.1
            {
                alarming = true;
            }
        }

        let mut head = e.provider_name.clone();
        if e.account_id != "main" && !e.account_label.is_empty() {
            head.push_str(&format!(" ({})", e.account_label));
        }
        if !e.plan.is_empty() {
            head.push_str(&format!(" · {}", e.plan));
        }
        if !e.status_text.is_empty() {
            head.push_str(&format!(" [{}]", e.status_text));
        }
        lines.push(escape_pango(&head));

        for lim in &e.limits {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let pct = (lim.percent * 100.0).round().clamp(0.0, 100.0) as u32;
            let reset = format_countdown(&lim.resets_at, now_secs);
            let line = if reset.is_empty() {
                format!("  {}: {pct}%", lim.label)
            } else {
                format!("  {}: {pct}% · {reset}", lim.label)
            };
            lines.push(escape_pango(&line));
        }

        if let Some(bal) = &e.balance {
            let code = bal.currency.to_ascii_uppercase();
            let money = if let Some(sym) = currency_symbol(&code) {
                format!("{sym}{:.2}", bal.remaining.max(0.0))
            } else if code.is_empty() {
                format!("{:.2}", bal.remaining.max(0.0))
            } else {
                format!("{:.2} {code}", bal.remaining.max(0.0))
            };
            lines.push(escape_pango(&format!("  Balance: {money}")));
        }
    }

    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let percentage = top_pct
        .map(|p| (p * 100.0).round().clamp(0.0, 100.0) as u32)
        .unwrap_or(0);
    let text = match top_pct {
        Some(_) => format!("{GLYPH} {percentage}%"),
        None => GLYPH.to_string(),
    };
    let class = if report.entries.is_empty() {
        "empty"
    } else if alarming {
        "critical"
    } else if percentage >= 75 {
        "warning"
    } else {
        "normal"
    };
    let tooltip = if lines.is_empty() {
        "Quotum: no subscriptions found".to_string()
    } else {
        lines.join("\n")
    };

    WaybarOutput {
        text,
        tooltip,
        percentage,
        class,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::model::{Balance, LimitWindow, SCHEMA_VERSION};

    #[test]
    fn formats_peak_class_and_escapes_pango() {
        let report = Report {
            schema_version: SCHEMA_VERSION,
            generated_at: "2026-12-26T12:00:00Z".into(),
            entries: vec![Entry {
                id: "codex/main".into(),
                provider_id: "codex".into(),
                provider_name: "Codex <Test> & Co".into(),
                account_id: "main".into(),
                account_label: "Main".into(),
                email: String::new(),
                plan: "Pro".into(),
                active: true,
                can_switch: false,
                can_launch: true,
                icon_id: "codex".into(),
                limits: vec![LimitWindow::new(
                    "Session (5-hour)",
                    0.92,
                    "2026-12-26T14:30:00Z".into(),
                )],
                balance: Some(Balance {
                    remaining: 5.0,
                    funded: 10.0,
                    currency: "USD".into(),
                }),
                status: EntryStatus::Ok,
                status_text: String::new(),
                help_text: String::new(),
                fetched_at_ms: 0,
                next_poll_ms: 0,
                stale: false,
            }],
        };
        let now_ms = parse_rfc3339_to_epoch_secs("2026-12-26T12:00:00Z").unwrap() * 1000;
        let out = format(&report, now_ms);
        assert_eq!(out.percentage, 92);
        assert_eq!(out.class, "critical");
        assert!(out.text.ends_with("92%"));
        assert!(out.tooltip.contains("Codex &lt;Test&gt; &amp; Co · Pro"));
        assert!(out.tooltip.contains("2h 30m"));
        assert!(out.tooltip.contains("Balance: $5.00"));
    }
}
