# Changelog

## [0.3.0] - 2026-12-25

### Для пользователей
- Просмотр статуса напоминаний и профилей колонок.
- Создание напоминаний из чата.
- Подтверждение и откладывание напоминания на 15 минут цветными кнопками под уведомлением.
- Переключение взрослого и детского профиля для каждой колонки.
- Отправка текста на домашний пейджер.

### Added
- `Adult` and `Child` profiles persisted in SQLite by `station-companion-mcp`.
- Fast voice routes `/v1/voice` and `/v1/voice/{station}`.
- `FeedKind::MtprotoRss` news source with Bearer authentication and voice-oriented news cleanup.
- Telegram remote on `teloxide` 0.17.0 and `tg-raw` v0.4.0 with colored inline ack, snooze, and profile buttons.

### Changed
- Fired reminders are now held in the `fired` state, and the `station-hw` acknowledge gesture is synchronized with the server.
- The deploy workflow now requires exactly one `SHA256SUMS` entry for the binary, pins provenance verification to the release tag and release workflow, swaps the binary atomically through staging files, checks `/healthz` (and `/readyz` when the baseline was ready), and rolls back without dumping service logs.
- The deploy health check is configured with `HEALTH_BASE_URL` (default `http://127.0.0.1:18105`) in place of `HEALTHZ_URL`.

## [0.2.2] - 2026-12-22

### Fixed
- `station-hw`: wrap multi-LED 7-segment clock updates (`restore_clock_snapshot`, `render_clock_temp_at_brightness`, `set_clock_degree`) in serialized `<model>:sync:clock-0/1` `1 -> 0` hardware bulk-commit transactions matching `leds-yandex-aw21036` and `leds-aw2101x`, preventing per-channel `system_wq` kworker races that intermittently dropped one colon dot (`:` -> `.`) on Station Midi (`cucumber`).
- `station-hw`: normalize torn colon pairs (`p3`/`q3`, `DH`/`DL`) when restoring clock snapshots, skip torn mid-animation frames before ambient weather starts, and issue an atomic idle `chip->br_buf` flush after stock `maind` animations settle.

## [0.2.1] - 2026-12-22

### Added
- Optional `proximity_near_threshold` and `proximity_far_threshold` fields on `DeviceProfile` in `station-protocol`, so per-model TOML profiles can override the built-in AW96105 hysteresis bounds (defaults stay 900 near / 700 far).
- `station-hw` now honors profile thresholds via `ProximityDetector::with_thresholds`, falling back to the built-in bounds with a `tracing::warn!` when a profile supplies an invalid pair (`near <= 0` or `far >= near`).
- Low-cardinality Prometheus metrics in `station-hw` `/metrics`: gauges for active ring and clock priority, audio playback, ambient lux, and proximity diff, plus counters for dispatched commands, metric scrapes, proximity acks, and nightlight auto-triggers.
- CLI version flag (`-V` / `--version`) on both `station-hw` and `station-companion-mcp`.
- Direct GitHub Security Advisory reporting URL in `SECURITY.md`.

### Changed
- `profiles/cucumber.toml` ships `has_proximity = false` by default. On Station Midi the `aw96105` node at `/sys/bus/i2c/devices/1-0012/diff` exposes top-glass capacitive touch pads whose idle delta jitter (-600 to +2400) crosses the generic 900/700 proximity threshold and false-triggers nightlight and gesture acks. The profile documents calibrated `proximity_near_threshold = 18000` and `proximity_far_threshold = 10000` examples for users who tune touch-wake.

### Fixed
- `station-hw` ticker now publishes hardware gauge samples once per tick and refreshes active ring/clock priority and audio gauges on every `/metrics` scrape, so dashboards never show stale state after an effect expires.

## [0.2.0] - 2026-12-20

### Added
- Multi-station routing in `station-companion-mcp`: configure `[station_hw_urls]` aliases, point speakers to `POST /mcp/{station}` (or `?station=<alias>`), and pass optional `station` (`<alias>` or `"all"`) to `station_control` (defaults to the calling speaker).
- Best-effort broadcast of reminder and Telegram pager LED pulses across all configured speakers so one offline speaker never blocks the other.
- `weather_targets()` now falls back to deduplicated `station_hw_urls` plus `station_hw_url` when `weather_station_urls` is empty.

## [0.1.1] - 2026-12-18

### Added
- `scheduler_last_tick_age_seconds` Prometheus gauge in `station-companion-mcp` `/metrics` to detect reminder scheduler stalls in Zabbix / Prometheus.

## [0.1.0] - 2026-12-17

### Added
- `station-protocol`, `station-telemetry`, `station-hw`, and `station-companion-mcp` workspace crates.
- 20s/5s/5s ambient clock, outdoor temperature, feels-like (blinking degree), and European AQI display cycle with quiet night hours.
- 10 MCP tools including `weather_details`, `morning_briefing`, multi-stage reminders, RSS/Atom news digest, radio search, and optional `telegram` pager feature.
- GitHub Actions CI, security scanning, and SLSA provenance release workflows.
