# Changelog

## [1.0.0] - 2026-12-27

First public release of Quotum.

### Added
- Native Rust CLI core (`quotum`) with no daemon, no Electron, and no async runtime.
- 18 built-in real-quota providers: Claude Code, OpenAI Codex, Antigravity (Gemini), GitHub Copilot, Cursor, Grok, Factory Droid, OpenCode Go, Command Code, Kimi Code (including 2.x scoped global logins), MiniMax (global and China regions), Mistral Vibe (monthly billing allowances), Ollama Cloud (key and loopback local daemon), Amp, DeepSeek, OpenRouter, Z.ai, and Synthetic, plus declarative `custom` HTTPS JSON providers.
- Multi-account discovery and one-click switching via Omarchy's account registry for Claude, Codex, and Grok, plus isolated file-token aliases for Antigravity (`ag` and `ag2`..`agN`) using the official `agy` CLI.
- Burn-pace ticks and tooltips on fixed-length 5-hour and 7-day limit bars (comparing quota spent against elapsed window time, warning tint at 50%+ when ahead of pace).
- Native Omarchy (Hyprland) QML bar widget with English and Russian localization, plain-text UI hygiene, and keyboard navigation.
- `--waybar` JSON output mode with Pango-escaped tooltips, peak percentage, and status CSS classes for CachyOS Hyprland, Niri, Sway, Arch, and Fedora.
- Separate install scripts for Omarchy (`scripts/install-omarchy.sh`) and Waybar (`scripts/install-waybar.sh`), plus ready-to-use Waybar configs and an AUR `PKGBUILD` template.
- Hardened file, process, and network handling: `O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC` bounded reads, fixed HTTPS host allowlists, zero redirects, shell-free `secret-tool lookup` allowlist, read-only OAuth tokens, and 5-minute cooldowns on HTTP 401/403/429.
- GitHub Actions CI (`fmt`, strict `clippy`, `cargo test`, `cargo-deny`, JS model tests) and automated release builds with `SHA256SUMS`.

### Measured footprint (Linux x86_64)
- Stripped release binary: 3.0 MiB (`libc` and `libgcc_s` only)
- Idle memory: 0 MiB (no daemon)
- Cached refresh across 13 live accounts: 6.5 MiB peak RSS in 27 ms
- Dependency tree: 69 packages in `Cargo.lock`, 0 duplicate versions
