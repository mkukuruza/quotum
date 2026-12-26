<div align="center">

# Quotum

Native Rust quota, burn-pace, and multi-account monitor for 18 AI coding subscriptions on Linux.

[![CI](https://github.com/mkukuruza/quotum/actions/workflows/ci.yml/badge.svg)](https://github.com/mkukuruza/quotum/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/mkukuruza/quotum)](https://github.com/mkukuruza/quotum/releases)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
![Rust](https://img.shields.io/badge/rust-1.90%2B-orange.svg)
![Footprint](https://img.shields.io/badge/binary-3.0%20MiB%20%C2%B7%20idle%200%20MiB-e07a5f.svg)

<br />

<picture>
  <source media="(prefers-color-scheme: light)" srcset="assets/preview-light.png" />
  <source media="(prefers-color-scheme: dark)" srcset="preview.png" />
  <img src="preview.png" alt="Quotum panel showing limits, burn-pace ticks, and multi-account status on Omarchy" width="380" />
</picture>

</div>

One Rust binary fetches your limits and prints JSON. On Omarchy (Hyprland) a plain QML bar plugin renders it. On CachyOS Hyprland, Niri, Sway, Arch, or Fedora the same binary plugs straight into Waybar or a terminal.

There is no background daemon, no Electron, and no async runtime. Between refreshes nothing runs in memory.

## In action

Opening the panel from the Omarchy bar, checking the burn-pace tooltip, and switching the active Codex account in one click (no audio, fictional accounts):

<p align="center">
  <img src="preview.gif" alt="Silent capture of the Omarchy bar opening Quotum, hovering a burn-pace tooltip, and switching Codex accounts" width="420" />
</p>

Binary size, shared libraries, duplicate crates, and Waybar JSON output:

<p align="center">
  <img src="assets/cli-demo.gif" alt="Terminal output showing the 3.0 MiB binary, ldd, zero duplicate crates, and Waybar JSON output" width="620" />
</p>

## Why Quotum

| Metric | Quotum (Rust + QML / Waybar) | Typical Python polling scripts | Typical Electron / tray daemons |
| --- | --- | --- | --- |
| Idle RAM | `0 MiB` (no daemon) | `0 MiB` | `150 to 400+ MiB` |
| Cached refresh (13 accounts) | `27 ms`, `6.5 MiB` peak RSS (`1.2 ms` single) | `150 to 600+ ms` interpreter + SQLite | In-memory |
| Installed binary | `3.0 MiB` stripped (`libc`, `libgcc_s` only) | Interpreter + deps | `100+ MiB` |
| Dependency count | `69` crates in `Cargo.lock`, `0` duplicates | Varies | Hundreds to thousands |
| Disk writes | Hash-keyed cache only on change | Often re-parses large DBs every poll | Continuous logs / cache |
| Multi-account Antigravity | Official `agy` CLI + isolated file-token aliases | Internal Google API (ban risk) | Rarely supported |
| Burn-pace indicator | Built in on 5-hour and 7-day bars | Rare | Rare |

All Quotum numbers above were measured directly on Linux x86_64 with `wait4` against the stripped release binary.

## Supported providers

| Provider | Source | Multi-account / launch |
| --- | --- | --- |
| Claude Code | Anthropic OAuth usage via the CLI token | Omarchy account registry |
| OpenAI Codex | Codex CLI `app-server` per account home | Omarchy account registry |
| Antigravity (Gemini) | Official `agy -p /usage`, main plus isolated `~/.local/share/agy-accounts/*` aliases | Launch per alias |
| GitHub Copilot | GitHub quota API (`COPILOT_QUOTA_TOKEN`, Copilot CLI keyring, or `gh`) | Launch |
| Cursor | Connect JSON dashboard API (CLI auth or read-only IDE store) | Launch |
| Grok | xAI billing API (weekly credits and unified monthly) | Omarchy account registry |
| Factory Droid | `api.factory.ai` billing limits (read-only login) | Launch |
| OpenCode Go | Go gateway usage across saved sign-ins | Launch |
| Command Code | Credit ledger and subscription | Launch |
| Kimi Code | `api.kimi.com` / `api.kimi.ai`, including 2.x scoped global logins | Launch |
| MiniMax | Token Plan API (global and China regions) | Read-only |
| Mistral Vibe | Monthly Vibe Code and API allowances (`/v1/billing/budget`) | Launch |
| Ollama Cloud | `ollama.com/api/balance` or loopback local daemon | Read-only |
| Amp | Official `amp usage` CLI report | Launch |
| DeepSeek, OpenRouter, Z.ai, Synthetic | Single API key, single GET | Read-only |
| Custom | Declarative HTTPS JSON entries in `config.json` | Read-only |

Kiro, Qwen Code, and Hermes are intentionally excluded because those tools expose no quota API today, and Quotum avoids scanning large local session transcript databases.

Fixed-length windows (5-hour session, 5-hour rolling, 7-day weekly) draw a vertical pace tick comparing how much quota you spent against how far the window has elapsed. Hovering shows the burn rate and estimated time until exhaustion. Calendar months vary in length and omit the pace tick.

On Omarchy, the panel follows your active dark or light theme live, including muted text contrast and automatic monochrome brand icon switching (`*.svg` and `*-light.svg`).

## Install

### Omarchy (Hyprland)

Install the QML bar plugin straight from GitHub, then install the `quotum` binary from [GitHub Releases](https://github.com/mkukuruza/quotum/releases/latest) (or build both from source below):

```bash
omarchy plugin add https://github.com/mkukuruza/quotum --enable
```

To build both the release binary and the QML plugin from a clone:

```bash
scripts/install-omarchy.sh
omarchy bar put mkukuruza.quotum --section right
```

The script builds the release binary (`CARGO_BUILD_JOBS=2`, lowest CPU and I/O priority), installs it to `~/.local/bin/quotum`, and copies the QML plugin to `~/.config/omarchy/plugins/mkukuruza.quotum`.

### Dependencies

- Prebuilt binary: Linux x86_64 with `glibc` and `libgcc_s` only.
- Building from source: Rust 1.90+ (`cargo`).
- Optional runtime tools: `secret-tool` (for Secret Service keyring lookups), `omarchy-agent-account-use` (for switching Claude, Codex, and Grok accounts), and whichever agent CLIs you already use (`claude`, `codex`, `agy`, `copilot`, `amp`, `kimi`, `vibe`, `droid`, `cursor-agent`, `cmd`).

### Waybar (CachyOS Hyprland, Niri, Sway, Arch, Fedora)

```bash
scripts/install-waybar.sh
```

This installs `~/.local/bin/quotum` and copies sample files to `~/.local/share/quotum/waybar/`. Paste this into your Waybar config and add `style.css` to your stylesheet, then reload Waybar:

```jsonc
"custom/quotum": {
  "exec": "quotum usage --waybar",
  "return-type": "json",
  "interval": 300,
  "format": "{}",
  "tooltip": true,
  "on-click": "quotum usage --waybar",
  "on-click-middle": "quotum usage --force --waybar"
}
```

### Prebuilt release binary (no Rust required)

Download `quotum-<tag>-linux-x86_64.tar.gz` and `SHA256SUMS` from [GitHub Releases](https://github.com/mkukuruza/quotum/releases):

```bash
sha256sum -c SHA256SUMS --ignore-missing
tar -xzf quotum-<tag>-linux-x86_64.tar.gz
install -m 0755 quotum ~/.local/bin/quotum
```

### Arch / CachyOS PKGBUILD

A ready-to-build template lives in `contrib/aur/PKGBUILD`:

```bash
cd contrib/aur
makepkg -si
```

## Uninstall

On Omarchy:

```bash
omarchy plugin remove mkukuruza.quotum
omarchy bar remove mkukuruza.quotum
rm -rf ~/.local/bin/quotum ~/.config/omarchy/plugins/mkukuruza.quotum ~/.cache/quotum ~/.config/quotum
```

On Waybar, remove the `custom/quotum` entry from your Waybar config and stylesheet, then run:

```bash
rm -rf ~/.local/bin/quotum ~/.local/share/quotum ~/.cache/quotum ~/.config/quotum
```

## CLI and polling

```bash
quotum usage [--force] [--waybar] [--provider claude]
quotum providers
quotum switch codex <account>
quotum launch agy ag3
quotum check-config
```

Outside Omarchy, `quotum launch` starts the agent binary directly from `PATH` (`claude`, `codex`, `copilot`, `kimi`, `vibe`, `cursor-agent`, `amp`, `droid`, `cmd`). Account switching for Claude, Codex, and Grok uses `omarchy-agent-account-use` when present.

Different providers run across up to four threads. Accounts of the same provider run strictly one after another with a short pause between live calls. Each account caches its own answer in mode `0600`, keyed by a hash, without storing credentials.

Optional `~/.config/quotum/config.json`:

```json
{
  "default_interval_sec": 300,
  "default_stagger_ms": 250,
  "order": ["claude", "codex", "agy", "droid", "copilot"],
  "providers": {
    "codex": {
      "interval_sec": 120,
      "account_order": ["main", "work"],
      "accounts": { "work": { "interval_sec": 600 } }
    },
    "agy": { "launch_args": ["--dangerously-skip-permissions"] },
    "opencode": { "enabled": false }
  },
  "custom": [
    {
      "id": "myapi",
      "name": "My API",
      "url": "https://api.example.com/v1/quota",
      "auth_env": "MYAPI_KEY",
      "windows": [
        { "label": "Monthly", "percent_pointer": "/usage/used_ratio", "resets_pointer": "/usage/resets_at" }
      ]
    }
  ]
}
```

Intervals are clamped to 30..3600 seconds. `--force` bypasses the cache and cooldowns.

## Security model

- Regular files are opened with `O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC`, verified via `fstat` (regular file owned by the current user), and read with a hard size limit.
- Remote requests require HTTPS with fixed host allowlists per provider, zero redirects, a 10 s timeout, and a 1 MiB body limit. Plain HTTP is accepted only for strict loopback addresses (local Ollama daemon).
- Secret Service lookups use a strict shell-free `secret-tool lookup` allowlist (plain attribute tokens, even count, up to 8 args, 5 s timeout). Arbitrary `!command` entries are never executed.
- OAuth entries in Pi/OpenCode JSON stores are ignored when looking for static API keys. Refresh tokens are never rewritten or rotated, and HTTP 401/403/429 responses back off for 5 minutes.
- All text displayed in the QML UI and Waybar tooltips is stripped of control and bidi characters and rendered or escaped as plain text.

See [SECURITY.md](SECURITY.md) for reporting vulnerabilities.

## Development

Pull requests are welcome, including agent-assisted ones: point your agent at [AGENTS.md](AGENTS.md) and [CONTRIBUTING.md](CONTRIBUTING.md). See [CHANGELOG.md](CHANGELOG.md) for release notes.

```bash
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings -W clippy::large_futures -W clippy::unimplemented
cargo test --locked
node --test tests/qml_model_test.mjs
```

## License

MIT.
