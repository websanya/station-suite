# Observability

Both `station-hw` and `station-companion-mcp` expose uniform observability endpoints powered by `station-telemetry`:

- `GET /healthz` and `GET /readyz` (JSON liveness/readiness)
- `GET /status.json` (device sensors, active arbiter priorities, optional location)
- `GET /metrics` (Prometheus exposition format)
- Structured JSON logs on stdout/stderr (ready for Grafana Alloy / Promtail -> Loki)

## Exported Metrics

- `build_info{service,version,git_sha}` (gauge)
- `process_uptime_seconds` (gauge)
- `scheduler_last_tick_age_seconds` (gauge, `station-companion-mcp` only, detects reminder scheduler stalls)
- `mcp_requests_total`, `mcp_responses_total`, `reminders_fired_total`, `metrics_scrapes_total`, `voice_requests_total`, `radio_plays_total` (counters, `station-companion-mcp`; `radio_plays_total` counts radio play responses issued)
- `radio_relay_streams_total`, `radio_relay_errors_total` (counters, `station-companion-mcp`; they count relayed radio streams and relay errors, including upstream open failures, mid-stream failures, stalled clients, and 503 cap rejections)
- `radio_relay_active_streams` (gauge, `station-companion-mcp`; relay streams open right now)

## Ready-to-Import Templates

- `zabbix-station-template.yaml`: Zabbix 7.0/8.0 template using active Zabbix Agent 2 (`web.page.get` -> dependent items + triggers for availability, restarts, and scheduler stalls; no Prometheus server required).
- `grafana-station-dashboard.json`: Minimal 4-panel Grafana dashboard (uptime, scheduler tick age, MCP request rate, Loki log stream) with datasource variables `${DS_PROMETHEUS}` and `${DS_LOKI}`.
- `alloy-loki.example.alloy`: Grafana Alloy snippet for shipping `station-companion-mcp` journald logs and speaker syslog files to Loki.
- `rsyslog-station.example.conf`: rsyslog TCP receiver with secret redaction and JSON output for speaker logs over a private VPN/LAN.
