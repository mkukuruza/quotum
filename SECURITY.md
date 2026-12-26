# Security Policy

## Reporting a vulnerability

Please report security issues privately through GitHub Security Advisories for `mkukuruza/quotum` rather than opening a public issue. Include the affected version, steps to reproduce, and any relevant configuration (with tokens and personal emails removed).

## Security boundaries

Quotum is built to handle local agent credentials conservatively:
- Regular files are opened with `O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC`, checked via `fstat` for regular file type and current-user ownership, and read with hard size caps.
- Remote requests require HTTPS with per-provider host allowlists, zero redirects, a 10 s timeout, and a 1 MiB body limit. Plain HTTP is permitted only for strict loopback addresses (local Ollama daemon).
- Secret Service lookups execute `secret-tool lookup` directly without a shell using a strict attribute allowlist (plain tokens, even count, up to 8 arguments, 5 s deadline). Arbitrary `!command` entries are never run.
- Credentials and refresh tokens are never written to caches, logs, or reports. Refresh tokens are never rotated.
- Third-party strings are stripped of markup, control characters, and bidi overrides before reaching QML plain-text sinks or Pango-escaped Waybar tooltips.
