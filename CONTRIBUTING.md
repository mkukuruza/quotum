# Contributing

Thank you for helping keep Quotum small, fast, and dependable.

## Local checks

Run these inside the repository root before opening a pull request:

```bash
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings -W clippy::large_futures -W clippy::unimplemented
cargo test --locked
node --test tests/qml_model_test.mjs
```

If you changed QML or the plugin manifest, also validate the plugin:

```bash
omarchy plugin validate .
```

## AI-assisted pull requests

Agent-assisted PRs are welcome. Point your coding agent at [AGENTS.md](AGENTS.md) before making changes.

Every PR must complete the `## AI / Agent Disclosure` section in `.github/PULL_REQUEST_TEMPLATE.md`. CI (`.github/workflows/pr-policy.yml`) enforces that these fields are filled with real values (not placeholders):

- `AI-assisted`: `Yes` or `No`
- `Agent`: coding agent or harness name (e.g. `Claude Code`, `Codex CLI`, `Antigravity`, `Cursor`, `Droid`, `Pi`, or `none`)
- `Model`: exact model id used (or `none`)
- `Reasoning effort`: `low`, `medium`, `high`, `xhigh`, `max`, `default`, or `n/a`
- `Human review`: what a human reviewed and ran locally

## Adding a provider

Quotum only includes providers that expose a real quota, usage, or balance API (or an official CLI report such as `agy -p /usage` or `amp usage`). Providers that require scanning large local session transcript databases are intentionally out of scope.

Guidelines for new providers:
- Add zero unnecessary Rust crates. Keep `Cargo.lock` tight and duplicate-free.
- Pin exact HTTPS host allowlists and refuse redirects.
- Never rewrite or rotate another tool's refresh token.
- Add unit tests covering response parsing, edge cases, and invalid payloads.
- Do not add a provider row when the tool is not installed or signed in on the machine.
