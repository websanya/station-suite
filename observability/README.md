# Observability

Both `station-hw` and `station-companion-mcp` expose uniform observability endpoints powered by `station-telemetry`:

- `GET /healthz` and `GET /readyz` (JSON liveness/readiness)
- `GET /status.json` (device sensors, active arbiter priorities, optional location)
- `GET /metrics` (Prometheus exposition format)
- Structured JSON logs on stdout/stderr (ready for Grafana Alloy / Promtail -> Loki)

## Status fields in station-hw

`station-hw` adds these fields to `/status.json`:

- `build`
- `panel_ring` (`guarded-v1`)
- `nightlight_ack` (`rgb-v1`)
- `nightlight_state` (`on`, `off`, `other`, or `unknown`)
- `storage.executable` and `storage.staging`, each with `ok` and `space` (`available_bytes`, `total_bytes`, `available_inodes`, `read_only`)
- `storage.same_filesystem`

The `executable` role describes the filesystem that holds the running binary. The `staging` role uses `STATION_HW_STAGING_DIR` (default `/data/opt/.rollout`). If the default directory does not exist yet, `/data/opt` is sampled instead.

`space` is `null` when a filesystem cannot be sampled, and `same_filesystem` is `null` when either role is unavailable. `available_inodes` is `null` on filesystems without a fixed inode budget, such as UBIFS. Mount names and paths are not exported.

## Exported metrics

- `build_info{service,version,git_sha}` (gauge)
- `process_uptime_seconds` (gauge)
- `scheduler_last_tick_age_seconds` (gauge, `station-companion-mcp` only, detects reminder scheduler stalls)
- `mcp_requests_total`, `mcp_responses_total`, `reminders_fired_total`, `metrics_scrapes_total`, `voice_requests_total`, `radio_plays_total` (counters, `station-companion-mcp`; `radio_plays_total` counts radio play responses issued)
- `radio_relay_streams_total`, `radio_relay_errors_total` (counters, `station-companion-mcp`; they count relayed radio streams and relay errors, including upstream open failures, mid-stream failures, stalled clients, and 503 cap rejections)
- `radio_relay_active_streams` (gauge, `station-companion-mcp`; relay streams open right now)
- `station_hw_storage_ok`, `station_hw_storage_available_bytes`, `station_hw_storage_total_bytes`, `station_hw_storage_available_inodes`, `station_hw_storage_read_only` (gauges, `station-hw`, label `role="executable"` or `role="staging"`; `ok` and `read_only` are `1` or `0`, and unavailable values are `NaN`)

## Ready-to-import templates

- `zabbix-station-template.yaml`: Zabbix 7.0/8.0 template using active Zabbix Agent 2 (`web.page.get` -> dependent items + triggers for availability, restarts, and scheduler stalls; no Prometheus server required).
- `grafana-station-dashboard.json`: Minimal 4-panel Grafana dashboard (uptime, scheduler tick age, MCP request rate, Loki log stream) with datasource variables `${DS_PROMETHEUS}` and `${DS_LOKI}`.
- `alloy-loki.example.alloy`: Grafana Alloy snippet for shipping `station-companion-mcp` journald logs and speaker syslog files to Loki.
- `rsyslog-station.example.conf`: rsyslog TCP receiver with secret redaction and JSON output for speaker logs over a private VPN/LAN.
