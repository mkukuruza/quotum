# Quotum

Native Rust quota, burn-pace, and multi-account monitor for 18 AI coding subscriptions on Linux (`quotum` CLI + Omarchy QML panel `Panel.qml` / `Model.js` + Waybar JSON `--waybar` + GitHub Pages `docs/`).

Single sources of truth: dependencies and lints in `Cargo.toml`, plugin contract in `manifest.json`, CI checks in `.github/workflows/ci.yml`, PR disclosure gate in `.github/workflows/pr-policy.yml`, contributor guide in `CONTRIBUTING.md`.

## Boundaries

- **Dependencies:** keep `Cargo.lock` tight and duplicate-free (`cargo tree --duplicates --locked` outputs nothing). Prefer small `std` routines over new crates, keep async runtimes and heavy HTTP/crypto stacks out, and change dependencies only via `cargo add` / `cargo remove`.
- **Provider scope:** accept only providers with a real quota, usage, or balance API or an official CLI report (`agy -p /usage`, `amp usage`). Keep local transcript database scanners out of scope (why Kiro, Qwen Code, and Hermes are excluded).
- **Security:** open regular files with `O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC`, current-user ownership check, and a byte cap. Enforce per-provider HTTPS host allowlists, zero redirects, a 10 s timeout, and a 1 MiB body cap (plain HTTP only on loopback for local Ollama). Run `secret-tool lookup` only through the strict shell-free allowlist. Skip `type: "oauth"` entries when searching for static API keys, leave other tools' refresh tokens untouched, and strip control/bidi characters before UI display.
- **Plugin and UI:** commit regular files only (no symlinks, rejected by `omarchy plugin validate .`). Render untrusted text with `PlainText` (`Text.PlainText`), localize strings in `i18n/{en,ru}.json`, and ship paired monochrome icons (`assets/*.svg` + `*-light.svg`).
- **Privacy:** keep real emails, tokens, credentials, and build outputs out of code, tests, screenshots, GIFs, and commits. Use fictional placeholders in demos and fixtures.

## Checks before opening a PR

All checks below must pass cleanly:

```bash
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings -W clippy::large_futures -W clippy::unimplemented
cargo test --locked
test -z "$(cargo tree --duplicates --locked)"
node --test tests/qml_model_test.mjs
```

When touching `Panel.qml`, `PlainText.qml`, `Model.js`, `manifest.json`, `i18n/`, or `assets/`, also run:

```bash
omarchy plugin validate .
```

## Pull request rules (CI-enforced)

Every pull request runs `.github/workflows/pr-policy.yml`. Complete the `## AI / Agent Disclosure` section from `.github/PULL_REQUEST_TEMPLATE.md` accurately with real values (replace every `<...>` placeholder):

- `AI-assisted:` `Yes` or `No`
- `Agent:` exact coding agent or harness name (for example `Claude Code`, `Codex CLI`, `Antigravity`, `Cursor`, `Droid`, `Pi`, or `none`)
- `Model:` exact model identifier used (for example `claude-opus-4-6`, `gpt-5.4`, `gemini-3.1-pro`, or `none`)
- `Reasoning effort:` exact effort level (`low`, `medium`, `high`, `xhigh`, `max`, `default`, or `n/a`; short notes in parentheses allowed, for example `high (plan) / medium (edit)`)
- `Human review:` what a human reviewed and verified locally (at least 10 characters)

State AI assistance honestly whenever an agent wrote, edited, or generated any part of the PR. Missing fields, placeholder brackets, `unknown`/`tbd`, or `none` when `AI-assisted: Yes` fail CI automatically.

## Commits

Use short lowercase subjects: `<area>: <what changed>` (for example `codex: handle missing reset timestamp`).
