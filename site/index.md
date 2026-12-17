# station-suite

station-suite splits speaker automation in two. A 1.2 MB static binary on the device owns the LED ring, 7-segment clock, and proximity sensor, while a server-side MCP daemon handles news digests, weather, reminders, radio, and an optional Telegram pager.

Tested on rooted Yandex Station Midi (cucumber) and Station Lite 2 (plum). Not affiliated with or endorsed by Yandex. Assumes you already have root access; no rooting guides or vendor firmware are included.

## Four crates, clear split

- `station-hw`. Zero-tokio static aarch64-musl binary (~1.2 MB). Drives RGB rings, 4-digit 7-segment clock, nightlight, sunrise ramps, and proximity gestures with fail-closed auth.
- `station-companion-mcp`. Streamable HTTP MCP server exposing 10 tools. Covers multi-source RSS/Atom digests, multi-stage SQLite reminders, Radio Browser, Open-Meteo weather/AQI, and morning briefings.
- `station-protocol`. Strongly-typed wire commands, priority arbitration rules, and TOML hardware profiles (cucumber.toml, plum.toml).
- `station-telemetry`. Structured JSON logs, /healthz, /readyz, and Prometheus /metrics shared across daemons.

## Clock and ambient weather cycle

During daytime hours, station-hw rotates 20 seconds of stock time, 5 seconds of outdoor temperature, and 5 seconds of feels-like temperature with a blinking degree LED whenever the gap reaches 2°C. If European AQI crosses your threshold, a 5-second smog frame (such as A 55) appears without the degree sign. Before drawing, the daemon snapshots live LED brightness and checks two consecutive ticks for stability so volume changes and timers are never overwritten. Inside quiet night hours (23:00-07:00), the display stays on static time.

## Build and verify

```bash
cargo test --workspace --locked
cargo test -p station-companion-mcp --no-default-features --locked

CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld \
  cargo build --release --locked --target aarch64-unknown-linux-musl -p station-hw
```

## Frequently asked questions

### Does station-suite include rooting instructions or firmware?

No. It assumes you already have a root shell on your speaker and ships zero vendor files or firmware images.

### Can I run station-companion-mcp without Telegram?

Yes. The two-way Telegram pager is gated behind the optional telegram Cargo feature and stays dormant unless TELEGRAM_BOT_TOKEN is set.

### How does it stay safe when exposed on a LAN or VPN?

Both daemons bind 127.0.0.1 by default and refuse to start on non-loopback addresses without bearer tokens. RSS and Telegram content is wrapped in per-call nonce delimiters before reaching an LLM.

Source: https://github.com/websanya/station-suite
