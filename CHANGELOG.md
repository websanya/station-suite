# Changelog

## [0.1.1] - 2026-12-18

### Added
- `scheduler_last_tick_age_seconds` Prometheus gauge in `station-companion-mcp` `/metrics` to detect reminder scheduler stalls in Zabbix / Prometheus.

## [0.1.0] - 2026-12-17

### Added
- `station-protocol`, `station-telemetry`, `station-hw`, and `station-companion-mcp` workspace crates.
- 20s/5s/5s ambient clock, outdoor temperature, feels-like (blinking degree), and European AQI display cycle with quiet night hours.
- 10 MCP tools including `weather_details`, `morning_briefing`, multi-stage reminders, RSS/Atom news digest, radio search, and optional `telegram` pager feature.
- GitHub Actions CI, security scanning, and SLSA provenance release workflows.
