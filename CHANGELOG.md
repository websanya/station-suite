# Changelog

## [0.4.1] - 2026-12-26

### Для пользователей
- Потоки интернет-радио теперь проходят через встроенный прокси без ICY-метаданных, чтобы колонка стабильно воспроизводила Icecast и совместимые с HTTP/1.x SHOUTcast-потоки.
- Голосовые команды на русском понимают форму с инфинитивом («включить разговорное радио», «включить теплый ночник», «выключить ночник», «показать погоду на часах»).

### Added
- Bounded ICY-free HTTP stream relay in `station-companion-mcp` (`GET` and `HEAD /v1/radio/stream/{ticket}`, optional `.mp3`/`.aac`/`.ogg` suffix, ignores speaker query parameters such as `?vsid=`). Uses 128-bit random capability tickets (max 128, 24h sliding TTL, deduplicated with LRU eviction that skips active streams), concurrency caps of 16 streams in total and 4 per ticket, a 30s stalled-client timeout, a 12s upstream open deadline, DNS-pinned manual redirects without a total-stream timeout, and defense-in-depth `icy-metaint` byte stripping.
- `[radio]` config options `relay` (default `true`) and optional `stream_base_url` (validated `http://` or `https://` without credentials, query, or fragment; auto-derived from `listen` when bound to a non-loopback, non-wildcard IP).
- `radio_relay_streams_total` and `radio_relay_errors_total` counters and the `radio_relay_active_streams` gauge in `/metrics`.

### Changed
- `voice::handle_voice` and `radio_search` rewrite downstream playback URLs through `/v1/radio/stream/{ticket}.mp3` when the relay is active while keeping the original upstream URL in SQLite `radio_sessions.stream_url` so `radio_now(icy=true)` keeps reporting live track titles.
- `USER_AGENT` in `radio.rs` now uses `env!("CARGO_PKG_VERSION")` instead of a hardcoded version string.

### Fixed
- Yandex Station `audioclient` GStreamer playback failures (`GST_FLOW_NOT_NEGOTIATED (-4)` / `Can't typefind stream`) caused by `souphttpsrc` negotiating `application/x-icy` into `id3demux` on direct Icecast/SHOUTcast streams.
- Russian infinitive voice phrasing (`включить`, `выключить`, `поставить`, `запустить`, `остановить`, `показать`, `переключить`, `закрыть`) across hardware, reminder, and radio commands.

## [0.4.0] - 2026-12-26

### Для пользователей
- Свой список радиостанций в обычных плейлистах, изменения подхватываются без перезапуска.
- Голосовые команды на русском и английском для колонки, напоминаний и радио.
- Включение группы станций, переход к следующей и возврат к последней.
- Вопросы о том, какая это станция и что сейчас играет.
- В детском профиле доступны только станции, отмеченные как безопасные для детей.
- Станции из вашего списка по замыслу имеют приоритет над встроенным FM-радио ассистента.

### Added
- Radio catalog engine in `station-companion-mcp` with a `[radio]` section (`dir`, `search`, `country`, `mirrors`, rejecting unknown keys via `deny_unknown_fields`) and an optional `default_language` setting (`en` or `ru`).
- Local M3U/M3U8 directory loader with 20s hot reload by file metadata, UTF-8 BOM and CRLF support, quoted commas in `#EXTINF`, and fallback URLs from a repeated `tvg-id`.
- Multilingual aliases, `tvg-name`, group aliases, bilingual group synonyms (talk, news, music, kids, jazz, rock, classical, chill, ambient, electronic), and an explicit `child-safe="true"` allowlist flag (off by default).
- Duplicate alias warnings (the first file wins) and rejection of HLS playlists (`#EXT-X-TARGETDURATION`, `#EXT-X-STREAM-INF`) as catalog files.
- Public example catalog in `config/radio/public-radio.example.m3u8` (SomaFM Groove Salad, SomaFM Drone Zone, Radio Paradise Main Mix, WFMU Freeform, FIP Jazz). The binary bundles no commercial broadcaster URLs.
- CLI flags `--radio-check` and `--radio-import <query>` (with `--group`, `--file`, `--aliases`, `--child-safe`, collision-safe `tvg-id` suffixes, and atomic temp-file writes) that run before the `COMPANION_MCP_TOKEN` check.
- Trust-aware SSRF validation after DNS resolution, with pinned addresses and manual redirects for server-side stream preflight and ICY requests. Radio Browser streams, `rb-uuid` catalog entries (unless `allow-lan="true"` is set), and external redirects must resolve to public IPs (including blocking `192.0.0.0/24`, 6to4 `2002::/16`, and Teredo `2001::/32`). Hand-authored catalog entries without `rb-uuid` may use LAN or WireGuard addresses, while link-local, unspecified, multicast, and broadcast stay blocked.
- On-demand stream preflight (1.2s per URL, 3.0s shared total budget across candidates) and bounded ICY `StreamTitle` lookup (UTF-8 with a CP1251 fallback, stripped and capped to 200 characters).
- Persistent per-speaker `radio_sessions` table in SQLite (`station_id`, `station_name`, `group_name`, `stream_url`, `child_safe`, `updated_at`).
- MCP tools `radio_list` (optional `group`) and `radio_now` (reports the last started station with `updated_at` and optional `icy` title wrapped in per-call nonce markers).
- `radio_plays_total` counter in `station-companion-mcp` `/metrics` (counts radio play responses issued).

### Changed
- The MCP server now exposes 12 tools to the Adult profile and 10 to the Child profile.
- `radio_search` checks the local catalog first, validates Radio Browser URLs against public IPs, sanitizes station names (200 chars), returns `stream_id` in the `companion:radio:<id>` form, and wraps results in per-call nonce markers.
- Radio Browser search uses `/json/stations/search` without `hidebroken=true`, boosts exact normalized names and the optional country, prefers MP3, AAC, and AAC+, unconditionally filters `.pls`, `.asx`, `.m3u`, `.m3u8`, and `.xspf` wrappers and playlist content types, rejects non-public literal IP hosts, and expands Russian genre and brand names to English.
- `/v1/voice` and `/v1/voice/{station}` handle hardware, reminder ack, and radio intents in Russian and English, with the language taken from `req.lang`, the script, or `default_language`.
- Radio playback sets `active=true`. Non-radio commands and non-fatal radio errors keep `req.active`, so nightlight, clock, and ack commands leave the radio session alone.
- Bare "stop", "стоп", "pause", and "пауза" return `handled: false`, so stock firmware handles alarms and stops.
- Voice parsing strips the leading wake word, polite filler, and a trailing duration before radio queries.

### Fixed
- Child profile isolation for `/v1/voice/{station}` and the MCP radio tools. Both are limited to `child-safe="true"` catalog entries, Radio Browser is disabled, and a SQLite error falls back to Child.
- The Apple/tonearm guard matches whole words only, so «епл» inside «теплый» or «теплая» no longer triggers it.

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
