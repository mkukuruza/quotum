use quotum::accounts;
use quotum::cache;
use quotum::config::Config;
use quotum::error::QuotumError;
use quotum::fs_safe::FileLock;
use quotum::http::{Http, Reach};
use quotum::launcher;
use quotum::scheduler::{RunOptions, run};
use std::process::ExitCode;
use std::time::Duration;

const HELP: &str = "quotum: quota and accounts of AI coding subscriptions

USAGE
  quotum usage [--force] [--waybar] [--provider <id>]
  quotum switch <claude|codex|grok> <account>
  quotum launch <provider> [account]         start that agent in this terminal
  quotum providers                           what was found on this machine
  quotum check-config                        validate ~/.config/quotum/config.json
  quotum --version | --help
";

fn fail(error: &QuotumError) -> ExitCode {
    eprintln!("quotum: {error}");
    ExitCode::from(1)
}

fn usage(args: &[String]) -> ExitCode {
    let mut force = false;
    let mut waybar = false;
    let mut only: Option<&str> = None;
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--force" => force = true,
            "--waybar" => waybar = true,
            "--provider" => only = rest.next().map(String::as_str),
            _ => return fail(&QuotumError::Config("unknown option")),
        }
    }
    let config = match Config::load() {
        Ok(c) => c,
        Err(e) => return fail(&e),
    };
    // A second run waits for the first and then finds its answers fresh.
    let _lock = FileLock::acquire(&cache::dir().join("run.lock"), Duration::from_secs(90)).ok();
    let report = run(
        &config,
        &Http::new(Reach::PublicOnly),
        &RunOptions { force, only },
    );
    let serialized = if waybar {
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| i64::try_from(d.as_millis()).unwrap_or(0))
            .unwrap_or(0);
        serde_json::to_string(&quotum::waybar::format(&report, now_ms))
    } else {
        serde_json::to_string(&report)
    };
    match serialized {
        Ok(json) => {
            println!("{json}");
            ExitCode::SUCCESS
        }
        Err(e) => fail(&e.into()),
    }
}

fn providers_list() -> ExitCode {
    let config = match Config::load() {
        Ok(config) => config,
        Err(e) => return fail(&e),
    };
    for provider in quotum::providers::all(&config) {
        for account in provider.accounts() {
            println!(
                "{}/{}\tevery {}s\t{}",
                provider.id(),
                account.id,
                config.interval_sec(&provider.id(), &account.id),
                if config.account_enabled(&provider.id(), &account.id) {
                    "on"
                } else {
                    "off"
                }
            );
        }
    }
    ExitCode::SUCCESS
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("usage") => usage(&args[1..]),
        Some("switch") => match (args.get(1), args.get(2)) {
            (Some(p), Some(a)) => {
                accounts::switch(p, a).map_or_else(|e| fail(&e), |()| ExitCode::SUCCESS)
            }
            _ => fail(&QuotumError::Config(
                "switch needs a provider and an account",
            )),
        },
        Some("launch") => match args.get(1) {
            Some(p) => launcher::launch(p, args.get(2).map(String::as_str))
                .map_or_else(|e| fail(&e), |()| ExitCode::SUCCESS),
            None => fail(&QuotumError::Config("launch needs a provider")),
        },
        Some("providers") => providers_list(),
        Some("check-config") => match Config::load() {
            Ok(_) => {
                println!("ok");
                ExitCode::SUCCESS
            }
            Err(e) => fail(&e),
        },
        Some("--version" | "-V") => {
            println!("quotum {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Some("--help" | "-h") | None => {
            print!("{HELP}");
            ExitCode::SUCCESS
        }
        Some(_) => {
            eprint!("{HELP}");
            ExitCode::from(2)
        }
    }
}
