# Security Policy

## Reporting a Vulnerability

Please **do not** open a public GitHub issue for security vulnerabilities.

Instead, report vulnerabilities privately via the GitHub Security Advisory
form at <https://github.com/websanya/station-suite/security/advisories/new>
(`Security -> Advisories -> Report a vulnerability`), or by emailing the
maintainer directly.

Include:
- affected crate and version/commit
- reproduction steps or proof of concept
- impact assessment

You will receive an acknowledgment within 72 hours.

## Security Model

- `station-hw` and `station-companion-mcp` bind to loopback (`127.0.0.1`) by default.
- Non-loopback bindings **fail closed** without bearer tokens (`STATION_HW_TOKEN` / `COMPANION_MCP_TOKEN`).
- Secrets are loaded from environment variables or systemd `LoadCredential=`, never stored in TOML configs.
- External RSS/Telegram content is treated as untrusted data and wrapped in per-call nonce delimiters.
- `unsafe_code` is forbidden workspace-wide.
