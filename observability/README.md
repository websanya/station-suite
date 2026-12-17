# Observability

Both `station-hw` and `station-companion-mcp` expose uniform observability endpoints powered by `station-telemetry`:

- `GET /healthz` and `GET /readyz` (JSON liveness/readiness)
- `GET /status.json` (device sensors, active arbiter priorities, optional location)
- `GET /metrics` (Prometheus exposition format)
- Structured JSON logs on stdout/stderr (ready for Promtail / Grafana Alloy -> Loki)

## Core Metrics

- `station_up`
- `station_requests_total`
- `station_errors_total`
- `station_hardware_ops_total`

See `crates/station-telemetry/src/lib.rs` for label escaping and registry details.
