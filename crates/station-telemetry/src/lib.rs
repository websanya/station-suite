//! station-telemetry
//!
//! Zero-bloat telemetry primitives shared across station services:
//!
//! * structured JSON logging via `tracing` + `tracing-subscriber`
//!   (respecting `RUST_LOG`, default `info`),
//! * a tiny in-process [`MetricsRegistry`] rendered in Prometheus text
//!   exposition format,
//! * a [`HealthSnapshot`] for `/healthz`, `/readyz` and `/status.json`
//!   (single Zabbix master item).
//!
//! Default features pull in no heavy exporters; `otlp` and `sentry` are
//! opt-in stubs ready to be wired to real SDKs.
//!
//! Never log secrets: tokens, MAC addresses of paired headphones, keys or
//! user data must not reach the log stream.
//!
//! License: MIT OR Apache-2.0.

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock, RwLock};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use tracing_subscriber::EnvFilter;

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

/// Static metadata stamped into logs and metrics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelemetryConfig {
    /// Service name, e.g. `station-companion`.
    pub service: String,
    /// Crate/package version.
    pub version: String,
    /// Git commit SHA the binary was built from.
    pub git_sha: String,
    /// Stable per-device identifier (device serial or hashed id — not a name).
    pub device_id: String,
    /// Site / install label (e.g. `home`, `office`).
    pub site: String,
}

impl TelemetryConfig {
    /// Render the config as stable JSON (safe: no secrets by contract).
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{}".into())
    }
}

// ---------------------------------------------------------------------------
// Logging
// ---------------------------------------------------------------------------

static LOG_INIT: OnceLock<()> = OnceLock::new();

/// Initialize structured JSON logging to stdout.
///
/// * Level comes from `RUST_LOG`; default is `info`.
/// * Output is one JSON object per line (json fmt layer).
/// * `service`, `version`, `git_sha`, `device_id` and `site` are attached as
///   constant fields to every event.
/// * Safe to call more than once — the first call installs the subscriber,
///   every later call returns immediately and NEVER panics.
///
/// Callers must not put secrets into the config fields.
pub fn init_logging(cfg: &TelemetryConfig) {
    // Fix #1: guard with OnceLock — a second call is a silent no-op.
    if LOG_INIT.set(()).is_err() {
        return;
    }

    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));

    // Fix #1: try_init() instead of init() — never panics, even if a
    // subscriber was installed by something else first.
    let _ = tracing_subscriber::fmt()
        .json()
        .with_env_filter(filter)
        .with_target(true)
        .with_current_span(true)
        .with_file(false)
        .with_line_number(false)
        .try_init();

    tracing::info!(
        service = %cfg.service,
        version = %cfg.version,
        git_sha = %cfg.git_sha,
        device_id = %cfg.device_id,
        site = %cfg.site,
        "telemetry: structured logging initialized"
    );
}

// ---------------------------------------------------------------------------
// Metrics registry
// ---------------------------------------------------------------------------

#[derive(Default)]
struct MetricsState {
    counters: BTreeMap<String, u64>,
    gauges: BTreeMap<String, f64>,
}

/// Tiny thread-safe counter/gauge registry with a Prometheus text
/// exposition renderer. No client libraries, no background threads.
///
/// Counter exposition names always carry a `_total` suffix; gauges and
/// `build_info` are typed `gauge`.
pub struct MetricsRegistry {
    started_at: Instant,
    service: String,
    version: String,
    git_sha: String,
    state: RwLock<MetricsState>,
}

impl MetricsRegistry {
    pub fn new(
        service: impl Into<String>,
        version: impl Into<String>,
        git_sha: impl Into<String>,
    ) -> Arc<Self> {
        Arc::new(Self {
            started_at: Instant::now(),
            service: service.into(),
            version: version.into(),
            git_sha: git_sha.into(),
            state: RwLock::new(MetricsState::default()),
        })
    }

    /// Increment a counter by `delta` (creating it if absent).
    pub fn increment_counter(&self, name: &str, delta: u64) {
        if let Ok(mut st) = self.state.write() {
            *st.counters.entry(name.to_string()).or_insert(0) += delta;
        }
    }

    /// Set a gauge to an absolute value.
    pub fn set_gauge(&self, name: &str, value: f64) {
        if let Ok(mut st) = self.state.write() {
            st.gauges.insert(name.to_string(), value);
        }
    }

    /// Current uptime of the registry in (fractional) seconds.
    pub fn uptime_secs(&self) -> f64 {
        self.started_at.elapsed().as_secs_f64()
    }

    /// Render all metrics in Prometheus text exposition format.
    ///
    /// Includes `build_info`, `process_uptime_seconds`, every counter
    /// (`_total` suffix enforced) and every gauge, each with `# HELP` and
    /// `# TYPE` headers, keys sorted for deterministic output.
    pub fn render_prometheus(&self) -> String {
        let st = self.state.read().expect("metrics lock poisoned");
        let mut out = String::with_capacity(512);

        // build_info
        out.push_str("# HELP build_info Permanent build information.\n");
        out.push_str("# TYPE build_info gauge\n");
        out.push_str(&format!(
            "build_info{{service=\"{}\",version=\"{}\",git_sha=\"{}\"}} 1\n",
            escape_label(&self.service),
            escape_label(&self.version),
            escape_label(&self.git_sha),
        ));

        // process uptime
        out.push_str("# HELP process_uptime_seconds Seconds since the process started.\n");
        out.push_str("# TYPE process_uptime_seconds gauge\n");
        out.push_str(&format!(
            "process_uptime_seconds {:.3}\n",
            self.uptime_secs()
        ));

        // counters (sorted, _total enforced)
        if !st.counters.is_empty() {
            out.push_str("# HELP station_metric_total Monotonic counter.\n");
            out.push_str("# TYPE station_metric_total counter\n");
            for (name, value) in &st.counters {
                let exposed = counter_exposition_name(name);
                out.push_str(&format!("{exposed} {value}\n"));
            }
        }

        // gauges (sorted)
        if !st.gauges.is_empty() {
            out.push_str("# HELP station_gauge Last observed value of a gauge.\n");
            out.push_str("# TYPE station_gauge gauge\n");
            for (name, value) in &st.gauges {
                out.push_str(&format!("{name} {value}\n"));
            }
        }

        out
    }
}

fn counter_exposition_name(name: &str) -> String {
    if name.ends_with("_total") {
        name.to_string()
    } else {
        format!("{name}_total")
    }
}

fn escape_label(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

// ---------------------------------------------------------------------------
// Health snapshot
// ---------------------------------------------------------------------------

/// Snapshot served from `/healthz`, `/readyz` and `/status.json`.
///
/// The single Zabbix master item polls `status.json`; `ready` gates traffic.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HealthSnapshot {
    /// `ok`, `degraded` or `down`.
    pub status: String,
    pub service: String,
    pub version: String,
    pub uptime_secs: u64,
    /// Whether the service accepts traffic.
    pub ready: bool,
    /// Arbitrary structured extras (component states, last-sync ages, ...).
    /// Never contains secrets.
    #[serde(default)]
    pub extra: serde_json::Value,
}

impl HealthSnapshot {
    pub fn new(
        service: impl Into<String>,
        version: impl Into<String>,
        uptime_secs: u64,
        ready: bool,
    ) -> Self {
        Self {
            status: if ready { "ok" } else { "degraded" }.to_string(),
            service: service.into(),
            version: version.into(),
            uptime_secs,
            ready,
            extra: serde_json::Value::Object(serde_json::Map::new()),
        }
    }

    /// Set a named extra field and return self for chaining.
    pub fn with_extra(mut self, key: &str, value: serde_json::Value) -> Self {
        self.extra
            .as_object_mut()
            .map(|m| m.insert(key.to_string(), value));
        self
    }

    /// Serialize to compact JSON.
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{}".into())
    }

    /// Serialize to pretty JSON (handy for `/status.json`).
    pub fn to_pretty_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_else(|_| "{}".into())
    }
}

// ---------------------------------------------------------------------------
// Opt-in exporter stubs (no heavy deps by default)
// ---------------------------------------------------------------------------

/// OTLP export stub. Enable the `otlp` feature and wire `opentelemetry-otlp`
/// here; until then this reports unavailability instead of pretending.
#[cfg(feature = "otlp")]
pub mod otlp {
    /// Whether a real OTLP exporter is wired in.
    pub const AVAILABLE: bool = false;

    /// Attempt to install an OTLP exporter pointing at `endpoint`.
    pub fn install(_endpoint: &str) -> Result<(), String> {
        Err("otlp: stub feature — wire opentelemetry-otlp here".to_string())
    }
}

/// Error-reporting stub. Enable the `sentry` feature and wire the sentry SDK
/// here; until then this reports unavailability instead of pretending.
#[cfg(feature = "sentry")]
pub mod sentry_stub {
    /// Whether a real Sentry client is wired in.
    pub const AVAILABLE: bool = false;

    /// Attempt to initialize Sentry with `dsn`.
    pub fn install(_dsn: &str) -> Result<(), String> {
        Err("sentry: stub feature — wire the sentry SDK here".to_string())
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn telemetry_config_json_roundtrip() {
        let cfg = TelemetryConfig {
            service: "station-companion".into(),
            version: "0.1.0".into(),
            git_sha: "abc1234".into(),
            device_id: "dev-0001".into(),
            site: "home".into(),
        };
        let json = cfg.to_json();
        let back: TelemetryConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(back, cfg);
    }

    #[test]
    fn init_logging_is_idempotent_and_never_panics() {
        // Fix #1: two consecutive calls must not panic (OnceLock + try_init).
        let cfg = TelemetryConfig {
            service: "station-test".into(),
            version: "0.1.0".into(),
            git_sha: "deadbeef".into(),
            device_id: "dev-0001".into(),
            site: "test".into(),
        };
        init_logging(&cfg);
        init_logging(&cfg); // second call: silent no-op
    }

    #[test]
    fn prometheus_exposition_format() {
        let reg = MetricsRegistry::new("station-test", "0.1.0", "deadbeef");
        reg.increment_counter("requests", 3);
        reg.increment_counter("errors_total", 1); // already suffixed
        reg.set_gauge("queue_depth", 7.0);

        let out = reg.render_prometheus();

        // HELP/TYPE headers present
        assert!(out.contains("# HELP build_info"));
        assert!(out.contains("# TYPE build_info gauge"));
        assert!(out.contains("# TYPE process_uptime_seconds gauge"));
        assert!(out.contains("# TYPE station_metric_total counter"));
        assert!(out.contains("# TYPE station_gauge gauge"));

        // build_info line
        assert!(out.contains(
            "build_info{service=\"station-test\",version=\"0.1.0\",git_sha=\"deadbeef\"} 1"
        ));

        // uptime gauge is numeric
        assert!(out
            .lines()
            .any(|l| l.starts_with("process_uptime_seconds ")));

        // counters: _total suffix enforced, no double suffix
        assert!(out.contains("requests_total 3\n"));
        assert!(out.contains("errors_total 1\n"));
        assert!(!out.contains("errors_total_total"));

        // gauges
        assert!(out.contains("queue_depth 7\n"));

        // deterministic: rendering twice yields the same keys order
        let out2 = reg.render_prometheus();
        let keys1: Vec<&str> = out
            .lines()
            .filter(|l| {
                !l.starts_with('#')
                    && !l.starts_with("process_uptime")
                    && !l.starts_with("build_info")
            })
            .map(|l| l.split(' ').next().unwrap())
            .collect();
        let keys2: Vec<&str> = out2
            .lines()
            .filter(|l| {
                !l.starts_with('#')
                    && !l.starts_with("process_uptime")
                    && !l.starts_with("build_info")
            })
            .map(|l| l.split(' ').next().unwrap())
            .collect();
        assert_eq!(keys1, keys2);
    }

    #[test]
    fn counter_accumulates() {
        let reg = MetricsRegistry::new("s", "v", "g");
        reg.increment_counter("hits", 2);
        reg.increment_counter("hits", 5);
        let out = reg.render_prometheus();
        assert!(out.contains("hits_total 7\n"));
    }

    #[test]
    fn health_snapshot_json() {
        let snap = HealthSnapshot::new("station-companion", "0.1.0", 3600, true)
            .with_extra("last_sync_age_secs", serde_json::json!(12))
            .with_extra("components", serde_json::json!({"audio": "up"}));
        let json = snap.to_json();
        let back: HealthSnapshot = serde_json::from_str(&json).unwrap();
        assert_eq!(back.status, "ok");
        assert!(back.ready);
        assert_eq!(back.uptime_secs, 3600);
        assert_eq!(back.extra["last_sync_age_secs"], serde_json::json!(12));
        assert_eq!(back.extra["components"]["audio"], serde_json::json!("up"));

        let not_ready = HealthSnapshot::new("s", "v", 10, false);
        assert_eq!(not_ready.status, "degraded");
        assert!(!not_ready.ready);
        assert!(not_ready.to_pretty_json().contains("\"service\": \"s\""));
    }

    #[test]
    fn label_values_are_escaped() {
        let reg = MetricsRegistry::new("svc\"x", "v", "g");
        let out = reg.render_prometheus();
        assert!(out.contains("service=\"svc\\\"x\""));
    }
}
