## Summary

Describe what changed and why.

## AI / Agent Disclosure

Required by CI (`.github/workflows/pr-policy.yml`). Replace placeholders before opening the PR.

- AI-assisted: <Yes | No>
- Agent: <Claude Code | Codex CLI | Antigravity | Cursor | Pi | Droid | none>
- Model: <exact model id, e.g. claude-opus-4-6, gpt-5.4, or none>
- Reasoning effort: <low | medium | high | xhigh | max | default | n/a>
- Human review: <what you reviewed and verified locally>

## Checklist

- [ ] Followed `AGENTS.md` boundaries (no unnecessary crates, no symlinks, no personal data)
- [ ] `cargo fmt --check` passes
- [ ] `cargo clippy --all-targets --locked -- -D warnings -W clippy::large_futures -W clippy::unimplemented` passes
- [ ] `cargo test --locked` passes
- [ ] `cargo tree --duplicates --locked` outputs nothing
- [ ] `node --test tests/qml_model_test.mjs` passes
- [ ] If QML, manifest, `i18n/`, or `assets/` changed, `omarchy plugin validate .` passes
