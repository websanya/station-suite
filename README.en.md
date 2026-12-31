# station-suite

[Русский](README.md) | [Project page](https://websanya.github.io/station-suite/)

[![CI](https://github.com/websanya/station-suite/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/websanya/station-suite/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/websanya/station-suite)](https://github.com/websanya/station-suite/releases/latest)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/License-MIT%20OR%20Apache--2.0-green)](#license)

A Rust hardware daemon and MCP companion server for rooted Linux smart speakers. Hardware control stays on the speaker in a small static binary, while feeds, weather, reminders, radio, and an optional Telegram pager and remote run on a home server or VPS over Streamable HTTP MCP, with a separate fast HTTP route for voice.

Tested daily on rooted Yandex Station Midi (`cucumber`) and Station Lite 2 (`plum`). This project is not affiliated with or endorsed by Yandex (trademarks belong to their owners).

It assumes you already have root shell access. There are no rooting guides, firmware dumps, vendor configs, or extracted sounds in this repo.

## Workspace layout

The workspace has four crates:

- `station-protocol` defines the wire commands, priority arbitration order, and TOML hardware profiles (`profiles/cucumber.toml`, `profiles/plum.toml`).
- `station-telemetry` provides structured JSON logging, `/healthz`, `/readyz`, and Prometheus `/metrics`.
- `station-hw` runs on the speaker as a zero-tokio static `aarch64-unknown-linux-musl` binary (~1.2 MB). It owns the RGB ring, logo, nightlight, sunrise ramp, proximity sensor, and 4-digit 7-segment display.
- `station-companion-mcp` runs on a server and exposes 12 MCP tools (10 for the Child profile) to your voice bridge.

## What it does

During daytime hours the clock cycles through 20 seconds of stock time, 5 seconds of outdoor temperature, and (when the gap is at least 2°C) 5 seconds of feels-like temperature with a blinking degree LED. When European AQI crosses your threshold, a 5-second `A 55` frame joins the cycle.

Before drawing, `station-hw` snapshots the live LED brightness and segments and compares the clock digits and colon with local time. It yields the display to a native timer or animation immediately and restores only its own frame. The `--check-clock` flag covers this check.

`STATION_CLOCK_UTC_OFFSET_MINUTES` sets the local time offset. It is read at runtime, with a compile-time fallback. Inside the configured quiet window (such as `23:00-07:00`), the display stays on the stock clock.

The companion server exposes 12 MCP tools (10 in the `Child` profile):

- `news_digest` fetches RSS/Atom feeds and optional RSS-Bridge channels, strips ad markers, deduplicates items by Jaccard overlap, and wraps feed text in per-call nonce delimiters.
- `reminder_create`, `reminder_list`, and `reminder_ack` store multi-stage reminders in SQLite (for example, the evening before and one hour ahead).
- `radio_search` checks the local catalog first, then Radio Browser (filtering non-public IPs), returns `stream_id` in the `companion:radio:<id>` form, and wraps metadata in per-call nonce markers.
- `radio_list` lists catalog stations (the `group` argument is optional).
- `radio_now` reports the last started station (`updated_at`) and, with `icy: true`, looks up the ICY track title (capped at 200 chars and wrapped in per-call nonce markers).
- `weather_details` and `morning_briefing` pull temperature, wind, pressure in mmHg, 12-hour precipitation probability, and European AQI from Open-Meteo. The briefing combines weather, upcoming reminders, and fresh headlines.
- `station_control` forwards hardware commands to `station-hw` (for multi-speaker setups define `[station_hw_urls]`, point each speaker at `/mcp/<alias>`, and optionally pass `station` or `"all"`; reminder and pager LED pulses broadcast best-effort to every configured speaker).
- `pager_inbox` and `pager_send` provide an optional two-way Telegram pager behind a strict `chat_id` allowlist and a dedicated SOCKS5 proxy. It sits behind the default `telegram` Cargo feature and only polls when `TELEGRAM_BOT_TOKEN` is set.

Beyond the MCP tools:

- `Adult` and `Child` profiles are stored in SQLite. If SQLite returns an error while resolving the caller profile, `Child` applies.
- The fast voice routes `/v1/voice` and `/v1/voice/{station}` take Russian and English requests separately from MCP. The second one targets a specific speaker by alias.
- The `FeedKind::MtprotoRss` source type reads [tg-mtproto-rss](https://websanya.github.io/tg-mtproto-rss/) feeds with Bearer authentication and cleans up news items for voice playback.
- Fired reminders are held in the `fired` state, and the acknowledge gesture on `station-hw` is synchronized with the server.
- Reminder delivery is claimed atomically in SQLite, so concurrent ticks do not fire the same reminder twice.
- A Telegram remote built on `teloxide` 0.17.0 and `tg-raw` v0.4.0 offers colored inline buttons to acknowledge a reminder (ack), postpone it (snooze), and switch the profile (profile).

### News policy

The `STATION_NEWS_POLICY` variable points to a JSON file that maps a source name to `{"enabled": bool, "adult": bool}`. If the variable is set and the file is missing or corrupt, the policy fails closed.

The policy revision is published as `x-station-news` in `tools_list`. Before returning `news_digest`, the server checks the policy and caller profile again.

## Ring and nightlight

`station-hw` records which ring frames it owns. The record lives in `/run/station-ring` (`0700` directory, `uid=0`, `0600` file) and does not survive a reboot. During a frame transition it holds both the previous and the new colors, so after a restart the daemon clears only its own frames and leaves foreign animations alone.

On `cucumber`, the channels and frames of the 24 BGR LEDs `ring0..ring23` are matched exactly. `plum` has three one-based BGR LEDs `ring1..ring3`, and its matcher accounts for hardware white balance and whole-percent normalization. It was verified on 150 hardware samples and handles arbitrary palette colors, sunrise steps, and the nightlight without detaching `[led_ring_fb]`.

A user-triggered sunrise starts only on a free ring and never replaces an active alarm.

`/status.json` includes `build`, `panel_ring: "guarded-v1"`, `nightlight_ack: "rgb-v1"`, and `nightlight_state` (`"on"`, `"off"`, `"other"`, `"unknown"`). The server treats `{"ok": true}` as confirmation, with an optional `pending: true` field (`#[serde(default)]`). Russian and English voice replies distinguish a pending result (`pending: true`) from an unconfirmed one.

The `hw/notify.sh` helper handles local WAV notifications. While playback is running, it lowers `Master Playback Volume` temporarily and restores the previous level only if the volume was not changed manually.

## Unread hint

`station-hw` accepts only `unread` and `clear` datagrams on `/run/station-hints/unread.sock` (`0700` directory). No message text goes through the socket.

Between 08:00 and 22:00 local time, the ring lights once for 2 seconds (`pulse: false`, no pulsing) when audio is not playing and the ring, clock, and logo are idle. The hint needs `STATION_CLOCK_UTC_OFFSET_MINUTES` to be set and is enabled by default on verified rings. Set `STATION_HINT=0` to disable it.

## Radio

The catalog is configured in the `[radio]` section (`dir`, `search`, `country`, `mirrors`). The optional `default_language` setting (`en` or `ru`) picks the default language. M3U and M3U8 files are read from `dir`, and changes are picked up within about 20 seconds.

The loader handles UTF-8 BOM, CRLF, quoted commas in `#EXTINF`, multilingual aliases, `tvg-name`, group aliases, and built-in bilingual genre synonyms.

A repeated `tvg-id` adds a fallback URL. On a duplicate alias the first file wins (with a warning). HLS playlists are rejected. An example with public stations lives in `config/radio/public-radio.example.m3u8`.

```bash
station-companion-mcp --config companion.toml --radio-check
station-companion-mcp --config companion.toml --radio-import "jazz"
```

Import accepts `--group`, `--file`, `--aliases`, and `--child-safe`. Both commands run before the `COMPANION_MCP_TOKEN` check.

By voice you can:

- play a group and move on with "next station" or «следующая станция» (while radio is active, "next" and «дальше» work too)
- resume the last station with "play radio" or «включи радио»
- ask "what station is this" or «какая это станция» (while radio is active, "what is playing" and «что сейчас играет» work too)
- search with "find radio", «найди радио», or «включи радио 101» (catalog first, then Radio Browser)

Short "play <X>" and «включи <X>» count as radio only when the phrase contains "radio" or FM and matches a catalog station or group, so song titles aren't intercepted. Bare "stop", "pause", «стоп», and «пауза» stay with the stock firmware.

Stations in the local catalog take priority over the built-in assistant FM radio by design.

The `Child` profile in `/v1/voice/{station}` and the MCP radio tools only sees stations marked `child-safe="true"`. Merging a repeated `tvg-id` fails closed for both `child-safe` and `allow-lan`. The `child-safe` flag is off by default, Radio Browser is disabled for children, and a SQLite error falls back to `Child`.

Every stream URL is probed before playback (1.2s per URL, 3s total at most). Address checks run after DNS resolution for server-side preflight and ICY requests. Hand-authored catalog entries without `rb-uuid` may use LAN and WireGuard, while `rb-uuid` entries (unless `allow-lan="true"` is set), Radio Browser, and external redirects are limited to public IPs.

In the `[radio]` section, `relay` (default `true`) enables the built-in HTTP relay, and the optional `stream_base_url` sets the address the speaker uses to reach it. When `listen` is loopback or wildcard (`0.0.0.0`), `stream_base_url` must be set for the relay to activate. `GET/HEAD /v1/radio/stream/{ticket}` strips `icy-metaint` metadata for speaker GStreamer compatibility, while `radio_sessions.stream_url` keeps the upstream URL for `radio_now`.

Russian infinitive voice forms («включить», «выключить», «показать») work alongside imperatives.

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

## Rollout to a speaker

`deploy/rollout/` holds a reusable, sanitized rollout kit:

- `deploy.sh` with an explicit `PATH`, a 180s watchdog, `bootguard`, `retire_candidate`, health and probe polling with up to 15 tries, and a parameterized `ctlhash`
- `host.cucumber.example.sh` and `host.plum.example.sh` with example host settings (the `plum` one includes a `PREPARED` ALSA check and handling of the rotated `maind.log.1`)
- `space_plan.py` with a `--spotter-name` option, plus `test_space_plan.py`
- `rehearse-rollback.sh`, a containerized rollback rehearsal with 7 scenarios

Free space for the executable and staging directory is reported in `storage` in `/status.json` and in the `station_hw_storage_*` metrics.

### Upgrading from 0.4.x

If you already run 0.4.x, adjust the profiles before rolling out: set `ring_leds = 3` and `ring_led_prefix = "plum:red:ring"` in `profiles/plum.toml`, and `ring_led_prefix = "cucumber:red:ring"` in `profiles/cucumber.toml`.

`deploy/rollout/` updates `station-hw` together with the external `quasar-bridge` and assumes its `control.sh` starts before `S99zstation-hw` at boot (`S96` before `S99`).

## Verifying releases

Release archives ship with `SHA256SUMS`, a CycloneDX SBOM (`station-suite.cdx.json`), and SLSA build provenance:

```bash
gh attestation verify station-hw-aarch64-unknown-linux-musl --repo websanya/station-suite
```

## Other projects

- [station-panel](https://websanya.github.io/station-panel/) (Vue 3 and Legato UI web control panel for rooted smart speakers)
- [tonearm](https://websanya.github.io/tonearm/) (headless Apple Music daemon in Rust, HTTP MP3/FLAC, REST/SSE, MCP, and fast voice webhook for `quasar-bridge`)
- [tg-mtproto-rss](https://websanya.github.io/tg-mtproto-rss/) (passive Rust MTProto Telegram-to-RSS 2.0 bridge with SOCKS5)
- [All projects by websanya](https://websanya.github.io/)

---

Support on [Boosty](https://boosty.to/websanya) helps me test station-suite on more speaker models.

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE) at your option.
