# station-suite

[Русский](README.md) | [Project page](https://websanya.github.io/station-suite/)

A Rust hardware daemon and MCP companion server for rooted Linux smart speakers. Hardware control stays on the speaker in a small static binary, while feeds, weather, reminders, radio, and an optional Telegram pager and remote run on a home server or VPS over Streamable HTTP MCP, with a separate fast HTTP route for voice.

Tested daily on rooted Yandex Station Midi (`cucumber`) and Station Lite 2 (`plum`). This project is not affiliated with or endorsed by Yandex (trademarks belong to their owners). It assumes you already have root shell access. There are no rooting guides, firmware dumps, vendor configs, or extracted sounds in this repo.

## Workspace layout

The workspace has four crates:

- `station-protocol` defines the wire commands, priority arbitration order, and TOML hardware profiles (`profiles/cucumber.toml`, `profiles/plum.toml`).
- `station-telemetry` provides structured JSON logging, `/healthz`, `/readyz`, and Prometheus `/metrics`.
- `station-hw` runs on the speaker as a zero-tokio static `aarch64-unknown-linux-musl` binary (~1.2 MB). It owns the RGB ring, logo, nightlight, sunrise ramp, proximity sensor, and 4-digit 7-segment display.
- `station-companion-mcp` runs on a server and exposes 10 MCP tools to your voice bridge.

## What it does

During daytime hours the clock cycles through 20 seconds of stock time, 5 seconds of outdoor temperature, and (when the gap is at least 2°C) 5 seconds of feels-like temperature with a blinking degree LED. When European AQI crosses your threshold, a 5-second `A 55` frame joins the cycle. Before drawing, `station-hw` snapshots the live LED brightness and checks two consecutive ticks for stability; if stock firmware takes over the display (volume, timer, animation), restore is skipped. Inside the configured quiet window (such as `23:00-07:00`), the display stays on the stock clock.

The companion server exposes 10 MCP tools:

- `news_digest` fetches RSS/Atom feeds and optional RSS-Bridge channels, strips ad markers, deduplicates items by Jaccard overlap, and wraps feed text in per-call nonce delimiters.
- `reminder_create`, `reminder_list`, and `reminder_ack` store multi-stage reminders in SQLite (for example, the evening before and one hour ahead).
- `radio_search` queries Radio Browser for stream URLs.
- `weather_details` and `morning_briefing` pull temperature, wind, pressure in mmHg, 12-hour precipitation probability, and European AQI from Open-Meteo.
- `station_control` forwards hardware commands to `station-hw` (for multi-speaker setups define `[station_hw_urls]`, point each speaker at `/mcp/<alias>`, and optionally pass `station` or `"all"`; reminder and pager LED pulses broadcast best-effort to every configured speaker).
- `pager_inbox` and `pager_send` provide an optional two-way Telegram pager behind a strict `chat_id` allowlist and a dedicated SOCKS5 proxy. It sits behind the default `telegram` Cargo feature and only polls when `TELEGRAM_BOT_TOKEN` is set.

Beyond the MCP tools:

- `Adult` and `Child` profiles are stored in SQLite.
- The fast voice routes `/v1/voice` and `/v1/voice/{station}` take requests separately from MCP; the second one targets a specific speaker by alias.
- The `FeedKind::MtprotoRss` source type reads [tg-mtproto-rss](https://websanya.github.io/tg-mtproto-rss/) feeds with Bearer authentication and cleans up news items for voice playback.
- Fired reminders are held in the `fired` state, and the acknowledge gesture on `station-hw` is synchronized with the server.
- A Telegram remote built on `teloxide` 0.17.0 and `tg-raw` v0.4.0 offers colored inline buttons to acknowledge a reminder (ack), postpone it (snooze), and switch the profile (profile).

## Scope and tradeoffs

- Hardware profiles are verified on `cucumber` (including the `aw21036` `sync:clock-0/1` latch workaround) and `plum`. Other Linux sysfs LED boards should work with a matching TOML profile, though I have not tested them.
- Both daemons bind `127.0.0.1` by default and refuse to start on non-loopback addresses without bearer tokens (`STATION_HW_TOKEN` and `COMPANION_MCP_TOKEN`).
- Third-party tools like `bt-proxy`, `shairport-sync`, and `nqptp` are not bundled in release archives (install them from their upstream repos).

## Build and run

```bash
cargo test --workspace --locked
cargo test -p station-companion-mcp --no-default-features --locked

CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld \
  cargo build --release --locked --target aarch64-unknown-linux-musl -p station-hw
```

Copy `config/companion.example.toml` to `/etc/station-companion/companion.toml`, pass secrets via `EnvironmentFile` or systemd `LoadCredential=`, and install the units from `deploy/`. See `observability/README.md` for metrics and health endpoints.

## Verifying releases

Release archives ship with `SHA256SUMS`, a CycloneDX SBOM (`station-suite.cdx.json`), and SLSA build provenance:

```bash
gh attestation verify station-hw-aarch64-unknown-linux-musl --repo websanya/station-suite
```

## Other projects

- [tonearm](https://websanya.github.io/tonearm/): headless Apple Music daemon in Rust (HTTP/MP3, REST/SSE, MCP, fast voice webhook for `quasar-bridge`)
- [tg-mtproto-rss](https://websanya.github.io/tg-mtproto-rss/): passive Rust MTProto Telegram-to-RSS 2.0 bridge with SOCKS5
- [All projects by websanya](https://websanya.github.io/)

## License

Dual-licensed under [MIT](LICENSE-MIT) or Apache-2.0 at your option.
