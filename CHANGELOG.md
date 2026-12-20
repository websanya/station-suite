# Changelog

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
