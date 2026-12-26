//! Starting an agent in this terminal.

use crate::accounts::switch;
use crate::error::{QuotumError, Result};
use crate::process;
use std::process::Command;

fn exec(command: &mut Command) -> Result<()> {
    use std::os::unix::process::CommandExt;
    let _ = command.exec();
    Err(QuotumError::Command("could not start the agent"))
}

fn launch_or_omarchy(provider: &str, direct_bins: &[&str], extra: &[String]) -> Result<()> {
    if process::find_binary("omarchy-agent", &[]).is_some() {
        return exec(Command::new("omarchy-agent").args(["--inline", "--agent", provider]));
    }
    for bin in direct_bins {
        if let Some(path) = process::find_binary(bin, &[]) {
            return exec(Command::new(path).args(extra));
        }
    }
    Err(QuotumError::Command("agent binary not found on PATH"))
}

/// Starts the agent in this terminal. An isolated Antigravity alias keeps
/// its own file-stored login, and refuses to start where that setting no
/// longer works, since it would silently run on the main Google account.
pub fn launch(provider: &str, account: Option<&str>) -> Result<()> {
    let config = crate::config::Config::load()?;
    let extra = config.launch_args(provider);
    match (provider, account) {
        ("agy", Some(alias)) if alias != "ag" => crate::providers::antigravity::launch_alias(alias),
        ("agy", _) => exec(Command::new("agy").args(extra)),
        ("droid", _) => exec(Command::new("droid").args(extra)),
        ("commandcode", _) => {
            let bin = if process::find_binary("cmd", &[]).is_some() {
                "cmd"
            } else {
                "commandcode"
            };
            exec(Command::new(bin).args(extra))
        }
        ("claude" | "codex" | "grok", acct) => {
            if let Some(acct) = acct {
                switch(provider, acct)?;
            }
            launch_or_omarchy(provider, &[provider], extra)
        }
        ("opencode" | "copilot" | "kimi" | "vibe" | "amp", _) => {
            launch_or_omarchy(provider, &[provider], extra)
        }
        ("cursor", _) => launch_or_omarchy("cursor", &["cursor-agent", "cursor"], extra),
        _ => Err(QuotumError::Config("this provider has no launcher")),
    }
}
