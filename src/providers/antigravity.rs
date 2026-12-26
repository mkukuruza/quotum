//! Antigravity (`agy`): the main sign-in and every isolated alias account.
//!
//! Quota comes from the official CLI, `agy -p /usage --output-format json`,
//! so its own auth and refresh handle Google. An alias lives in
//! `~/.local/share/agy-accounts/<name>` and signs in through a token file
//! (`AGY_CLI_FORCE_FILE_TOKEN_STORAGE=1`), which keeps it off the keyring
//! account the main `agy` uses. If a build of `agy` drops that variable,
//! an alias would silently run on the main account, so it is never probed
//! or launched then.

use super::{Account, Ctx, Failure, FetchResult, Fetched, Provider};
use crate::cache;
use crate::creds;
use crate::error::{QuotumError, Result};
use crate::fs_safe;
use crate::model::{EntryStatus, LimitTick, LimitWindow, safe_id};
use crate::process;
use crate::time::reset_text;
use serde_json::Value;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::Duration;

const FORCE_ENV: &str = "AGY_CLI_FORCE_FILE_TOKEN_STORAGE";
const TOKEN_LIMIT: usize = 64 * 1024;

pub(crate) struct Antigravity;

fn aliases_root() -> PathBuf {
    creds::data_home().join("agy-accounts")
}

fn natural_key(name: &str) -> (String, u64, String) {
    let split = name
        .find(|c: char| c.is_ascii_digit())
        .unwrap_or(name.len());
    let (prefix, rest) = name.split_at_checked(split).unwrap_or((name, ""));
    // A very long run of digits saturates instead of failing to parse.
    let number = rest
        .bytes()
        .take_while(u8::is_ascii_digit)
        .fold(0u64, |acc, b| {
            acc.saturating_mul(10).saturating_add(u64::from(b - b'0'))
        });
    (prefix.to_ascii_lowercase(), number, name.to_string())
}

fn agy_binary() -> Option<PathBuf> {
    process::find_binary("agy", &[])
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    (0..haystack.len()).any(|i| {
        haystack
            .get(i..)
            .is_some_and(|tail| tail.starts_with(needle))
    })
}

fn binary_keeps_file_storage(path: &Path) -> bool {
    static ANSWER: OnceLock<bool> = OnceLock::new();
    *ANSWER.get_or_init(|| {
        let needle = FORCE_ENV.as_bytes();
        let overlap = needle.len().saturating_sub(1);
        let Ok(mut file) = std::fs::File::open(path) else {
            return false;
        };
        let mut buf = vec![0u8; 65_536];
        let mut tail_carry = Vec::with_capacity(overlap);
        let mut filled = 0usize;
        loop {
            let Some(tail) = buf.get_mut(filled..) else {
                return false;
            };
            let Ok(n) = file.read(tail) else {
                return false;
            };
            if n == 0 {
                return false;
            }
            let total = filled + n;
            let Some(slice) = buf.get(..total) else {
                return false;
            };
            if contains(slice, needle) {
                return true;
            }
            let keep = overlap.min(total);
            tail_carry.clear();
            if let Some(end) = slice.get(total.saturating_sub(keep)..) {
                tail_carry.extend_from_slice(end);
            }
            if let Some(head) = buf.get_mut(..tail_carry.len()) {
                head.copy_from_slice(&tail_carry);
            }
            filled = tail_carry.len();
        }
    })
}

#[derive(Default)]
struct TokenMeta {
    present: bool,
    email: String,
    plan: String,
}

fn plan_label(tier: &str) -> String {
    let lower = tier.to_ascii_lowercase();
    for word in ["ultra", "pro", "free"] {
        if lower.contains(word) {
            let mut letters = word.chars();
            return letters
                .next()
                .map(|c| c.to_ascii_uppercase().to_string() + letters.as_str())
                .unwrap_or_default();
        }
    }
    tier.strip_prefix("Google AI ")
        .unwrap_or(tier)
        .trim()
        .to_string()
}

fn token_meta(home: &Path) -> TokenMeta {
    let path = home.join(".gemini/antigravity-cli/antigravity-oauth-token");
    let Some(bytes) = fs_safe::read_regular_bounded(&path, TOKEN_LIMIT).ok() else {
        return TokenMeta::default();
    };
    // korsai-ignore[silent-error]: a corrupted token file is treated as unsigned
    let Ok(doc) = serde_json::from_slice::<Value>(&bytes) else {
        return TokenMeta::default();
    };
    let text = |k: &str| {
        doc.get(k)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string()
    };
    TokenMeta {
        present: doc.is_object(),
        email: text("id_token_email"),
        plan: plan_label(&text("user_tier")),
    }
}

/// `1 - remainingFraction`; a bucket with no fraction but a reset time is
/// spent; a disabled one says nothing.
fn used(bucket: &Value) -> Option<f64> {
    if bucket.get("disabled").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let field = |a: &str, b: &str| bucket.get(a).or_else(|| bucket.get(b));
    let remaining = field("remainingFraction", "remaining_fraction");
    let amount = field("remainingAmount", "remaining_amount");
    let has_reset = !reset_text(field("resetTime", "reset_time")).is_empty();
    match (remaining, amount) {
        (None, Some(a)) => {
            let zero = a.as_i64() == Some(0) || a.as_str() == Some("0");
            zero.then_some(1.0)
        }
        (None, None) => has_reset.then_some(1.0),
        (Some(r), _) => {
            let r = r.as_f64().filter(|r| r.is_finite())?;
            Some(((1.0 - r).clamp(0.0, 1.0) * 10_000.0).round() / 10_000.0)
        }
    }
}

fn str_of<'a>(v: &'a Value, keys: &[&str]) -> &'a str {
    keys.iter()
        .find_map(|k| v.get(*k).and_then(Value::as_str))
        .unwrap_or_default()
}

pub(crate) fn extract_limits(data: &Value) -> Option<Vec<LimitWindow>> {
    let groups: Vec<&Value> = data
        .get("groups")?
        .as_array()?
        .iter()
        .filter(|g| g.is_object())
        .collect();
    let gemini = groups.iter().find(|g| {
        str_of(g, &["displayName", "name"])
            .to_ascii_lowercase()
            .contains("gemini")
    });
    let buckets_of = |g: &Value| -> Vec<Value> {
        g.get("buckets")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    let (mut session, mut weekly) = (None, None);
    for b in gemini.map(|g| buckets_of(g)).unwrap_or_default() {
        let Some(u) = used(&b) else { continue };
        let window = str_of(&b, &["window"]).to_ascii_lowercase();
        let id = str_of(&b, &["bucketId", "id"]).to_ascii_lowercase();
        let name = str_of(&b, &["displayName", "name"]).to_ascii_lowercase();
        let reset = reset_text(b.get("resetTime").or_else(|| b.get("reset_time")));
        if window == "5h" || id.contains("5h") || name.contains("five") {
            session = Some(LimitWindow::new("Session (5-hour)", u, reset));
        } else if window == "weekly" || id.contains("weekly") || name.contains("week") {
            weekly = Some(LimitWindow::new("Weekly (7-day)", u, reset));
        }
    }
    let mut rows: Vec<LimitWindow> = session.into_iter().chain(weekly).collect();
    for group in groups.iter().filter(|g| Some(*g) != gemini) {
        let name = str_of(group, &["displayName", "name"]);
        let short = if name.to_ascii_lowercase().contains("claude") {
            "Claude/GPT"
        } else if name.is_empty() {
            "3P"
        } else {
            name
        };
        for b in buckets_of(group) {
            let Some(u) = used(&b).filter(|u| *u > 0.0) else {
                continue;
            };
            let weekly_bucket = str_of(&b, &["window"])
                .to_ascii_lowercase()
                .contains("week");
            let target = if weekly_bucket {
                "Weekly (7-day)"
            } else {
                "Session (5-hour)"
            };
            let tick = LimitTick {
                label: crate::model::sanitize_display(short, 32),
                percent: u,
            };
            if let Some(row) = rows.iter_mut().find(|r| r.label == target) {
                row.ticks.push(tick);
            } else {
                let reset = reset_text(b.get("resetTime").or_else(|| b.get("reset_time")));
                rows.push(LimitWindow::new(
                    &format!(
                        "{short} {}",
                        if weekly_bucket { "Weekly" } else { "Session" }
                    ),
                    u,
                    reset,
                ));
            }
        }
    }
    Some(rows)
}

fn shim_dir() -> Result<PathBuf> {
    let dir = cache::dir().join("shim");
    fs_safe::ensure_private_dir(&cache::dir())?;
    fs_safe::ensure_private_dir(&dir)?;
    let link = dir.join("xdg-open");
    if std::fs::symlink_metadata(&link).is_err() {
        std::os::unix::fs::symlink("/usr/bin/true", &link)
            .map_err(|e| QuotumError::io_at(&link, e))?;
    }
    Ok(dir)
}

enum Probe {
    Limits(Vec<LimitWindow>),
    Auth,
    Transport,
    Bad,
}

fn probe(agy: &Path, alias_home: Option<&Path>) -> Probe {
    let Ok(shim) = shim_dir() else {
        return Probe::Bad;
    };
    let mut command = Command::new(agy);
    command
        .args([
            "-p",
            "/usage",
            "--output-format",
            "json",
            "--log-file",
            "/dev/null",
        ])
        .env("BROWSER", "/usr/bin/true")
        .env(
            "PATH",
            format!(
                "{}:{}",
                shim.display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        );
    if let Some(home) = alias_home {
        command.env("HOME", home).env(FORCE_ENV, "1");
    }
    let out = match process::run(&mut command, Duration::from_secs(60)) {
        Ok(out) => out,
        Err(_) => return Probe::Transport,
    };
    let text = String::from_utf8_lossy(&out.stdout).to_ascii_lowercase();
    if text.contains("authentication required") {
        return Probe::Auth;
    }
    let Ok(doc) = serde_json::from_slice::<Value>(&out.stdout) else {
        return Probe::Bad;
    };
    let status_ok = doc
        .get("status")
        .and_then(Value::as_str)
        .is_none_or(|s| s.eq_ignore_ascii_case("SUCCESS"));
    if !out.success || !status_ok {
        let why = doc.to_string().to_ascii_lowercase();
        let any = |words: &[&str]| words.iter().any(|w| why.contains(w));
        return if any(&[
            "auth",
            "login",
            "sign in",
            "sign-in",
            "unauthenticated",
            "unauthorized",
            "401",
            "403",
        ]) {
            Probe::Auth
        } else if any(&[
            "timeout",
            "timed out",
            "connection",
            "dial",
            "lookup",
            "dns",
            "network",
            "unreachable",
            "eof",
        ]) {
            Probe::Transport
        } else {
            Probe::Bad
        };
    }
    doc.pointer("/command/data")
        .and_then(extract_limits)
        .map_or(Probe::Bad, Probe::Limits)
}

impl Provider for Antigravity {
    fn id(&self) -> String {
        "agy".into()
    }
    fn name(&self) -> String {
        "Gemini".into()
    }
    fn accounts(&self) -> Vec<Account> {
        let mut list = Vec::new();
        let real_home = creds::home();
        if agy_binary().is_some() && real_home.join(".gemini/antigravity-cli").is_dir() {
            let meta = token_meta(&real_home);
            list.push(Account {
                id: "ag".into(),
                label: "ag".into(),
                email: meta.email,
                plan: meta.plan,
                primary: true,
                active: true,
                home: None,
            });
        }
        let mut names: Vec<String> = std::fs::read_dir(aliases_root())
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| safe_id(n))
            .collect();
        names.sort_by_key(|n| natural_key(n));
        for name in names {
            let home = aliases_root().join(&name);
            let meta = token_meta(&home);
            list.push(Account {
                label: name.clone(),
                email: meta.email,
                plan: meta.plan,
                id: name,
                primary: false,
                active: false,
                home: meta.present.then_some(home),
            });
        }
        list
    }

    fn fetch(&self, _ctx: &Ctx, account: &Account) -> FetchResult {
        let Some(agy) = agy_binary() else {
            return Err(Failure::unavailable("Gemini", "agy was not found on PATH."));
        };
        let alias_home = if account.primary {
            None
        } else {
            let Some(home) = account.home.as_deref() else {
                return Err(Failure::new(
                    EntryStatus::AuthRequired,
                    "Waiting for sign-in",
                    &format!("Run `quotum launch agy {}` to sign in.", account.id),
                ));
            };
            if !binary_keeps_file_storage(&agy) {
                return Err(Failure::unavailable(
                    "Gemini",
                    "This agy dropped the file-storage sign-in setting; the alias is not probed so it cannot touch the main account.",
                ));
            }
            Some(home)
        };
        match probe(&agy, alias_home) {
            Probe::Limits(limits) if !limits.is_empty() => {
                let meta = token_meta(
                    alias_home
                        .map_or_else(creds::home, Path::to_path_buf)
                        .as_path(),
                );
                Ok(Fetched {
                    plan: meta.plan,
                    email: meta.email,
                    limits,
                    ..Fetched::default()
                })
            }
            Probe::Limits(_) | Probe::Bad => Err(Failure::unavailable(
                "Gemini",
                "agy returned no quota windows.",
            )),
            Probe::Auth => Err(Failure::auth(&format!(
                "Sign in again with `quotum launch agy {}`.",
                account.id
            ))),
            Probe::Transport => Err(Failure::unavailable(
                "Gemini",
                "Could not reach Google's quota service.",
            )),
        }
    }
}

/// Starts an alias account's agent here, linked to the shared config, and
/// stops it at once if the account turns out to be the main one.
pub(crate) fn launch_alias(alias: &str) -> Result<()> {
    if !safe_id(alias) {
        return Err(QuotumError::Config("bad account name"));
    }
    let agy = agy_binary().ok_or(QuotumError::Command("agy was not found on PATH"))?;
    if !binary_keeps_file_storage(&agy) {
        return Err(QuotumError::Config(
            "this agy dropped the file-storage sign-in setting; not starting, it would run on the main account",
        ));
    }
    let main = creds::home().join(".gemini");
    let home = aliases_root().join(alias);
    let cli = home.join(".gemini/antigravity-cli");
    std::fs::create_dir_all(&cli).map_err(|e| QuotumError::io_at(&cli, e))?;
    let link = |target: PathBuf, at: PathBuf| {
        if target.exists() && std::fs::symlink_metadata(&at).is_err() {
            // korsai-ignore[silent-error]: sharing the main config is a convenience; the alias works without it
            let _ = std::os::unix::fs::symlink(target, at);
        }
    };
    link(main.join("config"), home.join(".gemini/config"));
    for dir in ["skills", "mcp"] {
        link(main.join("antigravity-cli").join(dir), cli.join(dir));
    }
    let settings = cli.join("settings.json");
    if !settings.exists() {
        let _ = std::fs::copy(main.join("antigravity-cli/settings.json"), &settings);
    }
    let config = crate::config::Config::load()?;
    let mut command = Command::new(&agy);
    command
        .args(config.launch_args("agy"))
        .env("HOME", &home)
        .env(FORCE_ENV, "1");
    let started = std::time::SystemTime::now();
    let mut child = command
        .spawn()
        .map_err(|_| QuotumError::Command("could not start agy"))?;
    let pid = child.id();
    std::thread::spawn(move || watch_for_main_account(&cli, started, pid));
    let status = child
        .wait()
        .map_err(|_| QuotumError::Command("agy did not finish"))?;
    std::process::exit(status.code().unwrap_or(1));
}

fn watch_for_main_account(cli: &Path, started: std::time::SystemTime, pid: u32) {
    for _ in 0..40 {
        std::thread::sleep(Duration::from_millis(500));
        let newest = std::fs::read_dir(cli.join("log"))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("cli-"))
            .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
            .filter(|(m, _)| *m >= started)
            .max();
        let Some((_, path)) = newest else { continue };
        let Ok(bytes) = fs_safe::read_regular_bounded(&path, 4 << 20) else {
            continue;
        };
        let log = String::from_utf8_lossy(&bytes);
        if log.contains("because AGY_CLI_FORCE_FILE_TOKEN_STORAGE is set") {
            return;
        }
        if log.contains("keyringAuth: loaded token") {
            if let Some(p) = i32::try_from(pid)
                .ok()
                .and_then(rustix::process::Pid::from_raw)
            {
                // korsai-ignore[silent-error]: the notification below is sent whether or not the process was still there
                let _ = rustix::process::kill_process(p, rustix::process::Signal::TERM);
            }
            let _ = Command::new("notify-send")
                .args([
                    "-u",
                    "critical",
                    "Antigravity alias stopped",
                    "It started on the main Google account instead of its own. The account-separation setting stopped working.",
                ])
                .status();
            return;
        }
    }
}
