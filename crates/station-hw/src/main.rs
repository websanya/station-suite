//! `station-hw` daemon — HTTP control plane for a Yandex Station.
//!
//! Owns the hardware side ([`hw`]) and the ring/logo/clock arbitration
//! ([`arbiter`]), exposes a tiny std-only HTTP/1.1 API and a 1 Hz ticker
//! that expires slots, restores defaults and watches the AW96105 proximity
//! sensor (nightlight / gesture-to-ack).
//!
//! Security posture: binds loopback by default and FAILS CLOSED (exit 2)
//! when asked to bind a non-loopback address without an auth token;
//! concurrent connections are capped; every request has a hard 5 s total
//! deadline; headers are capped at 8 KiB and bodies at 16 KiB.

mod arbiter;
#[cfg(unix)]
mod hint;
mod hw;
mod storage;
const BUILD_VERSION: &str = match option_env!("STATION_HW_BUILD") {
    Some(v) => v,
    None => env!("CARGO_PKG_VERSION"),
};

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::json;
use station_protocol::{DeviceCommand, DeviceProfile, LedRequest, LedTarget, Priority, Rgb};
use station_telemetry::{init_logging, MetricsRegistry, TelemetryConfig};

use arbiter::ResourceArbiter;
use hw::ring::Paint;

const DEFAULT_LISTEN: &str = "127.0.0.1:18120";
const NIGHTLIGHT_SECS: u64 = 120;
const NIGHTLIGHT_COLOR: Rgb = Rgb::new(255, 147, 41);
/// Below this ambient lux (LTR-308) the room counts as dark.
const DARK_LUX: u32 = 12;
/// AW96105 diff value that counts as "hand near" (hysteresis upper edge).
const NEAR_THRESHOLD: i32 = 900;
/// AW96105 diff value that counts as "hand far" again (hysteresis lower edge).
const FAR_THRESHOLD: i32 = 700;
/// Sunrise ramp length ceiling: 3 hours (fix #6).
const SUNRISE_MAX_SECS: u64 = 10800;
/// Max concurrent TCP connections served at once (fix #4).
const MAX_CONNS: usize = 8;
/// Request header block cap (fix #4).
const MAX_HEADER_BYTES: usize = 8 * 1024;
/// Request body cap (fix #4).
const MAX_BODY_BYTES: usize = 16 * 1024;
/// Total per-request deadline (fix #4).
const REQUEST_DEADLINE: Duration = Duration::from_secs(5);
/// Ambient weather display cycle: 20s stock clock / 5s temp (or 5s actual + 5s feels-like).
const WEATHER_SHOW_SECS: u64 = 5;
const WEATHER_PHASE_SECS: u64 = 5;
const WEATHER_CLOCK_SECS: u64 = 20;
const WEATHER_MAX_TTL_SECS: u64 = 7200;

// ---------------------------------------------------------------------------
// Poison-proof mutex helper (fix #8)
// ---------------------------------------------------------------------------

/// Lock `m`, recovering the guard even if the mutex was poisoned by a panic
/// elsewhere. Used everywhere instead of `.lock().unwrap()`.
fn lk<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---------------------------------------------------------------------------
// RAII connection-slot guard
// ---------------------------------------------------------------------------

/// Decrements the live-connection counter on drop (`AcqRel`), so a slot can
/// never leak even if `handle_conn` panics mid-flight.
struct ConnGuard(Arc<AtomicUsize>);

impl Drop for ConnGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

fn panic_msg(p: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = p.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = p.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic payload".to_string()
    }
}

// ---------------------------------------------------------------------------
// Proximity detector (rising-edge with hysteresis)
// ---------------------------------------------------------------------------

struct ProximityDetector {
    near_at: i32,
    far_at: i32,
    near: bool,
}

impl ProximityDetector {
    #[cfg(test)]
    fn new() -> Self {
        Self {
            near_at: NEAR_THRESHOLD,
            far_at: FAR_THRESHOLD,
            near: false,
        }
    }

    /// Build a detector with profile-supplied thresholds.
    ///
    /// `None` falls back to the built-in defaults; an invalid pair
    /// (`near_at <= 0` or `far_at >= near_at`) also falls back to the
    /// defaults with a warning.
    fn with_thresholds(near_at: Option<i32>, far_at: Option<i32>) -> Self {
        let near_at = near_at.unwrap_or(NEAR_THRESHOLD);
        let far_at = far_at.unwrap_or(FAR_THRESHOLD);
        if near_at <= 0 || far_at >= near_at {
            tracing::warn!(
                near_at,
                far_at,
                "invalid proximity thresholds; falling back to defaults"
            );
            return Self {
                near_at: NEAR_THRESHOLD,
                far_at: FAR_THRESHOLD,
                near: false,
            };
        }
        Self {
            near_at,
            far_at,
            near: false,
        }
    }

    /// Feed a raw diff reading; `true` on the far -> near rising edge.
    ///
    /// MEDIUM fix: hysteresis — the state flips to *near* at `>= 900` and
    /// only back to *far* at `<= 700`, so noisy readings between the two
    /// thresholds can never chatter the edge detection.
    fn observe(&mut self, diff: i32) -> bool {
        if self.near {
            if diff <= self.far_at {
                self.near = false;
            }
            false
        } else if diff >= self.near_at {
            self.near = true;
            true
        } else {
            false
        }
    }
}

// ---------------------------------------------------------------------------
// Shared state
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum DegreeMode {
    Steady,
    Blink,
    Off,
}

#[derive(Clone)]
struct WeatherFrame {
    text: String,
    degree: DegreeMode,
}

#[derive(Clone)]
struct WeatherShowing {
    saved_snap: hw::ClockSnapshot,
    expected_snap: hw::ClockSnapshot,
    frames: Vec<WeatherFrame>,
    frame_idx: usize,
    deg_on: bool,
    phase_until: Instant,
}

struct AmbientWeather {
    text: String,
    show_degree: bool,
    expires_at: Instant,
    showing: Option<WeatherShowing>,
    /// Previous tick's idle clock snapshot: temp only triggers when two
    /// consecutive ticks match (so we never capture an active animation/volume).
    last_idle_snap: Option<hw::ClockSnapshot>,
    next_show_at: Instant,
}

/// 1 Hz bookkeeping for the clock sync latch heal (see
/// `tick_clock_sync_heal`): debounce the reset of a stuck stock-`maind`
/// sync latch and remember enough about the idle clock to issue exactly
/// one atomic bulk flush 1 s after any `maind` redraw leaves `p3`/`q3`
/// torn.
struct ClockSyncTracker {
    /// Consecutive ticks that saw `"1"` on `<model>:sync:clock-0/1`.
    latched_ticks: u8,
    /// Last idle clock snapshot observed by the heal tick.
    last_seen: Option<hw::ClockSnapshot>,
    /// Snapshot for which an atomic bulk flush was already issued.
    flushed_for: Option<hw::ClockSnapshot>,
    /// Consecutive balanced ticks with an unchanged snapshot (redraw
    /// debounce; the periodic re-flush fires at 10).
    steady_ticks: u8,
    /// Consecutive ticks that saw an unbalanced colon pair.
    unbalanced_ticks: u8,
}

impl ClockSyncTracker {
    fn new() -> Self {
        Self {
            latched_ticks: 0,
            last_seen: None,
            flushed_for: None,
            steady_ticks: 0,
            unbalanced_ticks: 0,
        }
    }

    /// Pure state transition for one 1 Hz heal tick.
    ///
    /// Returns `(reset_latch, flush_buffer)` - side-effect flags the
    /// caller applies after the call; the tracker itself performs no I/O.
    fn observe(
        &mut self,
        idle: bool,
        weather_showing: bool,
        latched: bool,
        current: Option<hw::ClockSnapshot>,
        balanced: bool,
    ) -> (bool, bool) {
        if !idle {
            self.latched_ticks = 0;
            self.last_seen = None;
            self.flushed_for = None;
            self.steady_ticks = 0;
            self.unbalanced_ticks = 0;
            return (false, false);
        }
        self.latched_ticks = if latched {
            self.latched_ticks.saturating_add(1)
        } else {
            0
        };
        let reset_latch = latched && self.latched_ticks >= 2;
        if reset_latch {
            self.latched_ticks = 0;
        }
        if weather_showing {
            self.last_seen = None;
            self.flushed_for = None;
            self.steady_ticks = 0;
            self.unbalanced_ticks = 0;
            return (reset_latch, false);
        }
        match current {
            Some(snap) => {
                let same_as_last = self.last_seen.as_ref() == Some(&snap);
                if !same_as_last {
                    self.flushed_for = None;
                    self.steady_ticks = 0;
                    self.unbalanced_ticks = 0;
                }
                let mut flush = false;
                if balanced {
                    self.unbalanced_ticks = 0;
                    if !latched && same_as_last {
                        self.steady_ticks = self.steady_ticks.saturating_add(1);
                        if self.flushed_for.as_ref() != Some(&snap) || self.steady_ticks >= 10 {
                            self.flushed_for = Some(snap.clone());
                            self.steady_ticks = 0;
                            flush = true;
                        }
                    }
                } else {
                    self.steady_ticks = 0;
                    self.unbalanced_ticks = self.unbalanced_ticks.saturating_add(1);
                }
                self.last_seen = Some(snap);
                (reset_latch, flush)
            }
            None => {
                self.last_seen = None;
                self.flushed_for = None;
                self.steady_ticks = 0;
                self.unbalanced_ticks = 0;
                (reset_latch, false)
            }
        }
    }
}

/// Parse `"actual"`, `"actual|feels"`, or `"actual|feels|A 85"` into frames.
/// Any frame starting with `'A'`/`'a'` (AQI) turns off the degree symbol;
/// the second numeric frame blinks the degree symbol ("feels like").
fn parse_weather_frames(text: &str, show_degree: bool) -> Vec<WeatherFrame> {
    let mut frames = Vec::new();
    for (idx, part) in text.split('|').enumerate() {
        let t = part.trim();
        if t.is_empty() {
            continue;
        }
        let degree = if !show_degree || t.starts_with('A') || t.starts_with('a') {
            DegreeMode::Off
        } else if idx == 0 {
            DegreeMode::Steady
        } else {
            DegreeMode::Blink
        };
        frames.push(WeatherFrame {
            text: t.to_string(),
            degree,
        });
    }
    frames
}

struct AppState {
    profile: Arc<DeviceProfile>,
    arbiter: Mutex<ResourceArbiter>,
    // Always lock the arbiter before the ring.
    ring: Mutex<hw::ring::Ring>,
    proximity: Mutex<ProximityDetector>,
    metrics: Arc<MetricsRegistry>,
    started_at: Instant,
    /// Last ambient lux seen while the ring was dark — guards against the
    /// LTR-308 reading its own ring glow as ambient light.
    ring_dark_baseline: Mutex<Option<u32>>,
    token: Option<String>,
    /// Live connection counter (fix #4).
    conns: Arc<AtomicUsize>,
    /// Generation counter for sunrise ramps (fix #6): every new sunrise
    /// bumps it, superseded ramps notice and stop drawing.
    sunrise_gen: Arc<AtomicU64>,
    ambient_weather: Mutex<Option<AmbientWeather>>,
    /// 1 Hz sync-latch / idle-flush bookkeeping.
    clock_sync_tracker: Mutex<ClockSyncTracker>,
}

// ---------------------------------------------------------------------------
// Snapshot / status JSON
// ---------------------------------------------------------------------------

fn snapshot(state: &Arc<AppState>, full: bool) -> String {
    let mut v = json!({
        "status": "healthy",
        "model": state.profile.model,
        "uptime_secs": state.started_at.elapsed().as_secs(),
    });
    if full {
        let (rp, cp) = {
            let a = lk(&state.arbiter);
            (
                a.active_ring().map(|r| r.priority.as_u16()).unwrap_or(0),
                a.active_clock().map(|c| c.priority.as_u16()).unwrap_or(0),
            )
        };
        v["build"] = json!(BUILD_VERSION);
        v["storage"] = storage::Storage::read().json();
        v["light_lux"] = json!(hw::read_light_lux(&state.profile));
        v["audio_playing"] = json!(hw::is_audio_playing());
        v["active_ring_priority"] = json!(rp);
        if hw::ring::verified_ring(&state.profile) {
            if lk(&state.ring).guarded() {
                v["panel_ring"] = json!("guarded-v1");
            }
            v["nightlight_ack"] = json!("rgb-v1");
            v["nightlight_state"] =
                json!(hw::ring::nightlight_state(&state.profile, NIGHTLIGHT_COLOR));
        }
        v["active_clock_priority"] = json!(cp);
        v["location"] = match hw::read_device_location() {
            Some((lat, lon)) => json!({ "lat": lat, "lon": lon }),
            None => serde_json::Value::Null,
        };
    }
    v.to_string()
}

fn err_body(msg: &str) -> Vec<u8> {
    json!({ "ok": false, "error": msg })
        .to_string()
        .into_bytes()
}

// ---------------------------------------------------------------------------
// Effects
// ---------------------------------------------------------------------------

fn trigger_nightlight(state: &Arc<AppState>, secs: u64) -> Paint {
    let req = LedRequest {
        target: LedTarget::Ring,
        color: NIGHTLIGHT_COLOR,
        priority: Priority::Nightlight,
        ttl_secs: secs,
        pulse: false,
    };
    set_ring(state, req)
}

fn set_ring(state: &AppState, req: LedRequest) -> Paint {
    let color = req.color;
    let defer = req.priority == Priority::Nightlight && !req.pulse;
    let mut result = Paint::Failed;
    lk(&state.arbiter).apply_ring(req, Instant::now(), || {
        result = lk(&state.ring).paint(&state.profile, color, defer);
        if result != Paint::Failed {
            // Invalidate a running sunrise even when another Alarm owns the slot.
            state.sunrise_gen.fetch_add(1, Ordering::SeqCst);
        }
        result != Paint::Failed
    });
    result
}

fn ring_reply(outcome: Paint) -> serde_json::Value {
    match outcome {
        Paint::Applied => json!({"ok":true}),
        Paint::Pending => json!({"ok":false,"pending":true}),
        Paint::Failed => json!({"ok":false}),
    }
}

fn sunrise_color(step: u32) -> Rgb {
    let f = step as f32 / 24.0;
    Rgb::new((255.0 * f) as u8, (150.0 * f * f) as u8, (40.0 * f) as u8)
}

fn accept_first_frame(result: Paint, cleanup: impl FnOnce()) -> bool {
    if result == Paint::Applied {
        return true;
    }
    cleanup();
    false
}

fn start_sunrise(
    a: &mut ResourceArbiter,
    secs: u64,
    now: Instant,
    paint: impl FnOnce() -> bool,
) -> bool {
    a.active_ring().is_none()
        && a.apply_ring(
            LedRequest {
                target: LedTarget::Ring,
                color: sunrise_color(24),
                priority: Priority::Alarm,
                ttl_secs: secs,
                pulse: false,
            },
            now,
            paint,
        )
}

#[test]
fn sunrise_cannot_replace_alarm() {
    let mut a = ResourceArbiter::new();
    let now = Instant::now();
    let mut dirty = true;
    assert!(!start_sunrise(&mut a, 60, now, || accept_first_frame(
        Paint::Pending,
        || dirty = false
    )));
    assert!(!dirty);
    assert!(a.active_ring().is_none());
    assert!(!start_sunrise(&mut a, 60, now, || false));
    assert!(start_sunrise(&mut a, 60, now, || true));
    assert!(!start_sunrise(&mut a, 60, now, || panic!(
        "wrote over active alarm"
    )));
}

/// Spawn a detached warm-amber sunrise ramp on the ring (fix #6).
///
/// The ramp first takes the ring slot in the arbiter at `Priority::Alarm`
/// with the duration clamped to `<= 10800` seconds, bumps the global sunrise
/// generation counter, and re-checks on every step that (a) its generation is
/// still the newest and (b) it still owns the ring slot before drawing. The
/// default ring state is restored only if it still owns the slot at the end.
fn spawn_sunrise(state: &Arc<AppState>, duration_secs: u64) -> bool {
    let secs = duration_secs.clamp(1, SUNRISE_MAX_SECS);

    // A user-triggered sunrise may start only on a free ring. Check both the
    // slot and the physical frame under the same lock as the first write.
    let start = Instant::now();
    let gen = {
        let mut a = lk(&state.arbiter);
        let mut ring = lk(&state.ring);
        if ring.pending_release() || (hw::ring::verified_ring(&state.profile) && !ring.guarded()) {
            return false;
        }
        if !start_sunrise(&mut a, secs, start, || {
            let result = ring.paint(&state.profile, sunrise_color(1), true);
            // Pending may follow a write whose readback was unstable.
            accept_first_frame(result, || {
                if ring.pending_release() {
                    ring.release(&state.profile);
                }
            })
        }) {
            return false;
        }
        state.sunrise_gen.fetch_add(1, Ordering::SeqCst) + 1
    };
    let profile = Arc::clone(&state.profile);
    let st = Arc::clone(state);

    thread::spawn(move || {
        let steps = 24u32;
        let step_ms = (secs * 1000 / u64::from(steps)).max(20);
        for i in 2..=steps {
            let next = start + Duration::from_millis(step_ms * u64::from(i - 1));
            while let Some(left) = next.checked_duration_since(Instant::now()) {
                if st.sunrise_gen.load(Ordering::SeqCst) != gen {
                    return;
                }
                thread::sleep(left.min(Duration::from_secs(1)));
            }
            let mut a = lk(&st.arbiter);
            if st.sunrise_gen.load(Ordering::SeqCst) != gen
                || !a
                    .active_ring()
                    .is_some_and(|r| r.priority == Priority::Alarm)
            {
                return;
            }
            let mut ring = lk(&st.ring);
            // Skip a busy frame and retry at the next step. The regular
            // ticker releases the last frame at the slot deadline.
            if ring.paint(&profile, sunrise_color(i), true) == Paint::Failed {
                a.end_sunrise();
                ring.release(&profile);
                return;
            }
        }
    });
    true
}

/// Serialize changes of ownership, expiry and I/O. A clock or logo timeout
/// must never reset a live ring. A failed off is retried on the next tick.
fn update_effects(state: &AppState, clear: Option<Priority>) -> bool {
    let mut a = lk(&state.arbiter);
    let had_ring = a.active_ring().is_some();
    let had_logo = a.active_logo().is_some();
    let had_clock = a.active_clock().is_some();
    let changed = match clear {
        Some(prio) => a.clear_priority(prio),
        None => a.tick(Instant::now()),
    };
    let mut released = true;
    let mut ring = lk(&state.ring);
    if a.active_ring().is_none() {
        if had_ring {
            state.sunrise_gen.fetch_add(1, Ordering::SeqCst);
        }
        ring.retry_recovery(&state.profile, NIGHTLIGHT_COLOR);
    }
    match a.active_ring() {
        None if had_ring || ring.pending_release() => {
            released = ring.release(&state.profile);
        }
        Some(r) if clear.is_none() && r.priority == Priority::Nightlight && !r.pulse => {
            ring.resume(&state.profile, r.color);
        }
        _ => {}
    }
    if released && clear == Some(Priority::Nightlight) {
        released = hw::ring::verified_off(&state.profile, NIGHTLIGHT_COLOR);
    }
    drop(ring);
    if had_logo && a.active_logo().is_none() {
        hw::restore_logo_default(&state.profile);
    }
    if had_clock && a.active_clock().is_none() {
        blank_clock(state);
    }
    released && (changed || clear == Some(Priority::Nightlight))
}

/// True while a clock effect owns the clock slot.
fn clock_active(state: &Arc<AppState>) -> bool {
    lk(&state.arbiter).active_clock().is_some()
}

/// Blank the 7-seg display (fix #12).
fn blank_clock(state: &AppState) {
    hw::render_clock_temp(&state.profile, "", false);
}

fn ack_alerts(state: &Arc<AppState>) {
    for prio in [Priority::Reminder, Priority::Alarm, Priority::Pager] {
        update_effects(state, Some(prio));
    }
}

/// Publish the current low-cardinality Prometheus gauges.
///
/// Single-instance daemon: no labels, scalar gauges and counters only.
fn refresh_gauges(state: &Arc<AppState>, lux: Option<u32>, prox_diff: Option<i32>) {
    let (rp, cp) = {
        let a = lk(&state.arbiter);
        (
            a.active_ring().map(|r| r.priority.as_u16()).unwrap_or(0),
            a.active_clock().map(|c| c.priority.as_u16()).unwrap_or(0),
        )
    };
    state
        .metrics
        .set_gauge("station_hw_active_ring_priority", f64::from(rp));
    state
        .metrics
        .set_gauge("station_hw_active_clock_priority", f64::from(cp));
    state.metrics.set_gauge(
        "station_hw_audio_playing",
        if hw::is_audio_playing() { 1.0 } else { 0.0 },
    );
    if let Some(l) = lux {
        state
            .metrics
            .set_gauge("station_hw_light_lux", f64::from(l));
    }
    if let Some(d) = prox_diff {
        state
            .metrics
            .set_gauge("station_hw_proximity_diff", f64::from(d));
    }
}

fn dispatch_command(state: &Arc<AppState>, body: &[u8]) -> String {
    let cmd: DeviceCommand = match serde_json::from_slice(body) {
        Ok(c) => c,
        Err(e) => return json!({ "ok": false, "error": e.to_string() }).to_string(),
    };
    state
        .metrics
        .increment_counter("station_hw_commands_total", 1);
    let now = Instant::now();
    let v = match cmd {
        DeviceCommand::Led(req) => {
            // Fix #7 (HIGH): Logo effects go through their own arbiter slot
            // and their own hw writer — they never touch (or preempt) the ring.
            match req.target {
                LedTarget::Ring => ring_reply(set_ring(state, req)),
                LedTarget::Logo => {
                    let mut a = lk(&state.arbiter);
                    let ok = a.acquire_logo(req.clone(), now);
                    if ok {
                        hw::write_logo_rgb(&state.profile, req.color);
                    }
                    json!({ "ok": ok })
                }
            }
        }
        DeviceCommand::Clock(req) => {
            // Consistent lock order everywhere: ambient_weather -> arbiter.
            let mut aw = lk(&state.ambient_weather);
            if req.priority == Priority::Weather {
                let ttl = req.ttl_secs.clamp(60, WEATHER_MAX_TTL_SECS);
                let showing = aw.as_ref().and_then(|a| a.showing.clone());
                let last_idle_snap = aw.as_ref().and_then(|a| a.last_idle_snap.clone());
                let next_show_at = aw.as_ref().map(|a| a.next_show_at).unwrap_or(now);
                *aw = Some(AmbientWeather {
                    text: req.text,
                    show_degree: req.show_degree,
                    expires_at: now + Duration::from_secs(ttl),
                    showing,
                    last_idle_snap,
                    next_show_at,
                });
                json!({ "ok": true })
            } else {
                let ok = lk(&state.arbiter).acquire_clock(req.clone(), now);
                if ok {
                    if let Some(entry) = aw.as_mut() {
                        entry.showing = None;
                        entry.last_idle_snap = None;
                    }
                    hw::render_clock_temp(&state.profile, &req.text, req.show_degree);
                }
                json!({ "ok": ok })
            }
        }
        DeviceCommand::Nightlight {
            enable,
            duration_secs,
        } => {
            if enable {
                let secs = if duration_secs == 0 {
                    NIGHTLIGHT_SECS
                } else {
                    duration_secs
                };
                ring_reply(trigger_nightlight(state, secs))
            } else {
                json!({ "ok": update_effects(state, Some(Priority::Nightlight)) })
            }
        }
        DeviceCommand::Sunrise { duration_secs } => {
            json!({ "ok": spawn_sunrise(state, duration_secs) })
        }
        DeviceCommand::SetAudioOutput(mode) => match hw::switch_bt_audio(&state.profile, mode) {
            Ok(()) => json!({ "ok": true }),
            Err(e) => json!({ "ok": false, "error": e }),
        },
        DeviceCommand::ClearPriority(priority) => {
            json!({ "ok": update_effects(state, Some(priority)) })
        }
        DeviceCommand::Speak(req) => {
            // Fix #2 consumer: the raw text is never passed through to maind;
            // hw::play_chime_or_audio enforces the http(s)/local-file rules.
            let target = req.audio_url.as_deref().or(req.text.as_deref());
            match target {
                Some(t) => match hw::play_chime_or_audio(t, state.profile.model == "cucumber") {
                    Ok(()) => json!({ "ok": true }),
                    Err(e) => json!({ "ok": false, "error": e }),
                },
                None => {
                    json!({ "ok": false, "error": "speak request has neither text nor audio_url" })
                }
            }
        }
    };
    v.to_string()
}

// ---------------------------------------------------------------------------
// Minimal HTTP/1.1 server
// ---------------------------------------------------------------------------

struct ParsedRequest {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

fn parse_request(buf: &[u8]) -> Option<ParsedRequest> {
    let pos = buf.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = std::str::from_utf8(&buf[..pos]).ok()?;
    let body = &buf[pos + 4..];
    let mut lines = head.lines();
    let mut parts = lines.next()?.split_whitespace();
    let method = parts.next()?.to_string();
    let path = parts.next()?.to_string();
    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    Some(ParsedRequest {
        method,
        path,
        headers,
        body: body.to_vec(),
    })
}

/// Content-Length header value, or 0 when absent/unparseable.
fn content_length(head: &str) -> usize {
    head.lines()
        .skip(1)
        .find(|l| l.to_ascii_lowercase().starts_with("content-length:"))
        .and_then(|l| {
            l.split_once(':')
                .map(|(_, v)| v.trim().parse::<usize>().unwrap_or(0))
        })
        .unwrap_or(0)
}

/// XOR-accumulator comparison: timing does not depend on the first
/// differing byte.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut acc = 0u8;
    for (x, y) in a.iter().zip(b) {
        acc |= x ^ y;
    }
    acc == 0
}

fn bearer_ok(headers: &HashMap<String, String>, expected: &str) -> bool {
    let want = format!("Bearer {expected}");
    match headers.get("authorization") {
        Some(got) => constant_time_eq(got.as_bytes(), want.as_bytes()),
        None => false,
    }
}

fn route(state: &Arc<AppState>, req: &ParsedRequest) -> (&'static str, &'static str, Vec<u8>) {
    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/healthz") | ("GET", "/readyz") => (
            "200 OK",
            "application/json",
            snapshot(state, false).into_bytes(),
        ),
        ("GET", "/status.json") => (
            "200 OK",
            "application/json",
            snapshot(state, true).into_bytes(),
        ),
        ("GET", "/metrics") => {
            state
                .metrics
                .increment_counter("station_hw_metrics_scrapes_total", 1);
            refresh_gauges(state, None, None);
            (
                "200 OK",
                "text/plain; version=0.0.4",
                (state.metrics.render_prometheus() + &storage::Storage::read().metrics())
                    .into_bytes(),
            )
        }
        ("POST", "/v1/command") => {
            if let Some(tok) = &state.token {
                if !bearer_ok(&req.headers, tok) {
                    return (
                        "401 Unauthorized",
                        "application/json",
                        json!({ "ok": false, "error": "bad token" })
                            .to_string()
                            .into_bytes(),
                    );
                }
            }
            (
                "200 OK",
                "application/json",
                dispatch_command(state, &req.body).into_bytes(),
            )
        }
        ("POST", "/v1/ack") => {
            if let Some(tok) = &state.token {
                if !bearer_ok(&req.headers, tok) {
                    return (
                        "401 Unauthorized",
                        "application/json",
                        json!({ "ok": false, "error": "bad token" })
                            .to_string()
                            .into_bytes(),
                    );
                }
            }
            ack_alerts(state);
            (
                "200 OK",
                "application/json",
                json!({ "ok": true }).to_string().into_bytes(),
            )
        }
        _ => (
            "404 Not Found",
            "application/json",
            json!({ "ok": false, "error": "not found" })
                .to_string()
                .into_bytes(),
        ),
    }
}

fn write_response(
    stream: &mut TcpStream,
    code: &str,
    ctype: &str,
    body: &[u8],
) -> std::io::Result<()> {
    let head = format!(
        "HTTP/1.1 {code}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}

fn handle_conn(state: Arc<AppState>, mut stream: TcpStream) -> std::io::Result<()> {
    // Fix #4 (HIGH): hard 5 s total deadline for the whole request.
    let start = Instant::now();
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 2048];
    let mut early: Option<(&'static str, Vec<u8>)> = None;

    loop {
        // Deadline bookkeeping (elapsed-based, so no Instant overflow).
        if start.elapsed() >= REQUEST_DEADLINE {
            early = Some(("408 Request Timeout", err_body("request deadline exceeded")));
            break;
        }
        let remaining = REQUEST_DEADLINE.saturating_sub(start.elapsed());
        stream.set_read_timeout(Some(remaining))?;

        let n = match stream.read(&mut chunk) {
            Ok(n) => n,
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                early = Some(("408 Request Timeout", err_body("read timeout")));
                break;
            }
            Err(_) => return Ok(()), // peer vanished; nothing to answer
        };
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);

        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            // Fix #4: header block capped at 8 KiB.
            if pos + 4 > MAX_HEADER_BYTES {
                early = Some((
                    "431 Request Header Fields Too Large",
                    err_body("header block too large"),
                ));
                break;
            }
            let head = String::from_utf8_lossy(&buf[..pos]);
            let cl = content_length(&head);
            // Fix #4: bodies capped at 16 KiB.
            if cl > MAX_BODY_BYTES {
                early = Some(("413 Content Too Large", err_body("body too large")));
                break;
            }
            if buf.len() >= pos + 4 + cl {
                break;
            }
        } else if buf.len() > MAX_HEADER_BYTES + MAX_BODY_BYTES {
            early = Some(("413 Content Too Large", err_body("request too large")));
            break;
        }
    }

    let (code, ctype, body) = match early {
        Some((c, b)) => (c, "application/json", b),
        None => match parse_request(&buf) {
            Some(req) => route(&state, &req),
            None => (
                "400 Bad Request",
                "application/json",
                err_body("malformed request"),
            ),
        },
    };
    write_response(&mut stream, code, ctype, &body)
}

fn serve(state: Arc<AppState>, addr: SocketAddr) -> std::io::Result<()> {
    let listener = TcpListener::bind(addr)?;
    {
        let _guard = lk(&state.arbiter);
        lk(&state.ring).recover(&state.profile, NIGHTLIGHT_COLOR);
    }
    tracing::info!(addr = %addr, "station-hw listening");
    for stream in listener.incoming() {
        match stream {
            Ok(mut s) => {
                // Fix #4: cap concurrent connections at 8; over the cap the
                // peer immediately gets a 503 and the socket is closed.
                let prev = state.conns.fetch_add(1, Ordering::AcqRel);
                if prev >= MAX_CONNS {
                    state.conns.fetch_sub(1, Ordering::AcqRel);
                    let _ = write_response(
                        &mut s,
                        "503 Service Unavailable",
                        "application/json",
                        &err_body("too many connections"),
                    );
                    continue;
                }
                let guard = ConnGuard(Arc::clone(&state.conns));
                let st = Arc::clone(&state);
                if let Err(e) = thread::Builder::new().spawn(move || {
                    let _guard = guard;
                    if let Err(p) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        handle_conn(st, s)
                    })) {
                        tracing::error!(panic = %panic_msg(&*p), "connection handler panicked");
                    }
                }) {
                    tracing::error!(error = %e, "failed to spawn connection thread");
                }
            }
            Err(e) => tracing::debug!(error = %e, "accept failed"),
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// 1 Hz ticker
// ---------------------------------------------------------------------------

/// Whether the unread hint ring may light up. A runtime `STATION_HINT` wins
/// over the compile-time value, and a non-UTF-8 runtime value fails closed
/// and turns hints off.
#[cfg(unix)]
fn hints_enabled(runtime: Option<&std::ffi::OsStr>, compiled: Option<&str>) -> bool {
    match runtime {
        Some(raw) => matches!(raw.to_str(), Some("1" | "true")),
        None => matches!(compiled, None | Some("1" | "true")),
    }
}

fn ticker(state: Arc<AppState>) {
    #[cfg(unix)]
    let hints = hints_enabled(
        std::env::var_os("STATION_HINT").as_deref(),
        option_env!("STATION_HINT"),
    );
    #[cfg(unix)]
    let mut hint = if hw::ring::verified_ring(&state.profile) && hints {
        hint::bind()
            .map_err(|_| tracing::warn!("inbox indication unavailable"))
            .ok()
    } else {
        None
    };
    loop {
        thread::sleep(Duration::from_secs(1));
        let st = Arc::clone(&state);
        if let Err(p) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            tick_once(&st);
            #[cfg(unix)]
            if let Some(sock) = hint.as_mut() {
                hint::poll(sock, &st);
            }
        })) {
            tracing::error!(panic = %panic_msg(&*p), "ticker tick panicked; continuing");
        }
    }
}

fn tick_once(state: &Arc<AppState>) {
    update_effects(state, None);
    tick_clock_sync_heal(state);
    tick_ambient_weather(state);
    if !state.profile.capabilities.has_proximity {
        refresh_gauges(
            state,
            hw::read_light_lux(&state.profile),
            hw::read_proximity_max(&state.profile),
        );
        return;
    }
    // LTR-308 self-glare guard: only refresh the ambient baseline while
    // the ring is dark, so ring glow never counts as room light.
    let ring_idle = lk(&state.arbiter).active_ring().is_none();
    let mut lux_sample: Option<u32> = None;
    if ring_idle {
        lux_sample = hw::read_light_lux(&state.profile);
        if let Some(l) = lux_sample {
            *lk(&state.ring_dark_baseline) = Some(l);
        }
    }
    let dark = lk(&state.ring_dark_baseline).is_none_or(|l| l < DARK_LUX);
    let alert = {
        let a = lk(&state.arbiter);
        let p = a
            .active_ring()
            .map(|r| r.priority)
            .or_else(|| a.active_clock().map(|c| c.priority));
        matches!(p, Some(Priority::Reminder) | Some(Priority::Alarm))
    };
    let Some(diff) = hw::read_proximity_max(&state.profile) else {
        refresh_gauges(state, lux_sample, None);
        return;
    };
    if lk(&state.proximity).observe(diff) {
        if alert {
            // gesture toward the station: ack the pending Reminder/Alarm.
            state
                .metrics
                .increment_counter("station_hw_proximity_acks_total", 1);
            ack_alerts(state);
        } else if dark && ring_idle {
            state
                .metrics
                .increment_counter("station_hw_nightlight_auto_triggers_total", 1);
            trigger_nightlight(state, NIGHTLIGHT_SECS);
        }
    }
    refresh_gauges(state, lux_sample, Some(diff));
}

/// 1 Hz clock sync heal.
///
/// (1) A stuck stock-`maind` sync latch (`<model>:sync:clock-0/1` left at
/// `"1"`) is cleared only after `"1"` has been seen on 2 consecutive
/// ticks, so a 1 Hz tick is unlikely to race a mid-transaction bulk commit.
///
/// (2) Once the clock is idle (no clock effect, no weather animation) and
/// the colon pair is balanced AND unchanged for a full tick, the kernel
/// `chip->br_buf` is re-committed with exactly one atomic bulk flush -
/// healing any `maind` SMP kworker race on `p3`/`q3` within 1 s. A redraw
/// (changed snapshot) re-arms the debounce, and a still-steady display is
/// re-flushed every 10 balanced ticks as a safety net. All transitions
/// live in [`ClockSyncTracker::observe`]; this tick only reads sysfs and
/// applies the returned side effects.
fn tick_clock_sync_heal(state: &Arc<AppState>) {
    // Consistent lock order: ambient_weather before arbiter.
    let weather_showing = {
        let aw = lk(&state.ambient_weather);
        aw.as_ref().and_then(|e| e.showing.as_ref()).is_some()
    };
    let idle = !clock_active(state);
    let latched = idle && hw::is_clock_sync_latched(&state.profile);

    // Skip the snapshot when the heal path cannot act on it (not idle,
    // weather showing, no clock, no latch), but still run `observe()` with
    // no snapshot so the tracker state resets cleanly.
    let (current, balanced) = if idle && !weather_showing && state.profile.capabilities.has_clock {
        let names = hw::clock_led_names(&state.profile);
        if names.has_sync_latch {
            let snap = hw::snapshot_clock(&state.profile);
            let balanced = snap
                .as_ref()
                .is_some_and(|s| hw::clock_colons_balanced(&names, s));
            (snap, balanced)
        } else {
            (None, true)
        }
    } else {
        (None, true)
    };

    let (reset_latch, flush) = {
        let mut tracker = lk(&state.clock_sync_tracker);
        tracker.observe(idle, weather_showing, latched, current, balanced)
    };
    if reset_latch {
        hw::reset_clock_sync_if_latched(&state.profile);
    }
    if flush {
        hw::flush_clock_sync_buffer(&state.profile);
    }
}

impl AmbientWeather {
    fn yield_display(&mut self, now: Instant) {
        self.showing = None;
        self.last_idle_snap = None;
        self.next_show_at = now + Duration::from_secs(WEATHER_CLOCK_SECS);
    }
}

fn tick_ambient_weather(state: &Arc<AppState>) {
    // Consistent lock order: ambient_weather -> arbiter (clock_active).
    let mut aw = lk(&state.ambient_weather);
    if clock_active(state) {
        if let Some(entry) = aw.as_mut() {
            entry.showing = None;
            entry.last_idle_snap = None;
        }
        return;
    }
    let Some(entry) = aw.as_mut() else {
        return;
    };
    let now = Instant::now();
    if let Some(mut sh) = entry.showing.clone() {
        // Check if user disabled clock or maind took over the display.
        if !hw::clock_display_enabled()
            || hw::snapshot_clock(&state.profile).as_ref() != Some(&sh.expected_snap)
        {
            entry.yield_display(now);
            return;
        }

        if now >= sh.phase_until {
            let next_idx = sh.frame_idx + 1;
            if let Some(frame) = sh.frames.get(next_idx) {
                let deg_on = frame.degree != DegreeMode::Off;
                let Some(next) =
                    hw::weather::draw(&state.profile, &sh.expected_snap, Some(&frame.text), deg_on)
                else {
                    entry.yield_display(now);
                    return;
                };
                sh.expected_snap = next;
                sh.frame_idx = next_idx;
                sh.deg_on = deg_on;
                sh.phase_until = now + Duration::from_secs(WEATHER_PHASE_SECS);
                entry.showing = Some(sh);
                return;
            }
            // Done showing weather: restore saved stock clock snapshot.
            hw::weather::restore(&state.profile, &sh.expected_snap, &sh.saved_snap);
            entry.yield_display(now);
            return;
        }

        // During blinking frame (feels-like), toggle the degree LED every 1s tick.
        if let Some(frame) = sh.frames.get(sh.frame_idx) {
            if frame.degree == DegreeMode::Blink {
                let next_deg = !sh.deg_on;
                let Some(next) =
                    hw::weather::draw(&state.profile, &sh.expected_snap, None, next_deg)
                else {
                    entry.yield_display(now);
                    return;
                };
                sh.expected_snap = next;
                sh.deg_on = next_deg;
                entry.showing = Some(sh);
            }
        }
        return;
    }
    if now >= entry.expires_at {
        *aw = None;
        return;
    }
    if now >= entry.next_show_at {
        let frames = parse_weather_frames(&entry.text, entry.show_degree);
        if frames.is_empty() {
            return;
        }
        let total_secs = (frames.len() as u64) * WEATHER_PHASE_SECS;
        let guard_sec = 58u64.saturating_sub(total_secs);
        let sec = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() % 60)
            .unwrap_or(30);
        if sec >= guard_sec || sec <= 1 {
            entry.last_idle_snap = None;
            return;
        }
        let Some(snap) = hw::snapshot_clock(&state.profile) else {
            entry.last_idle_snap = None;
            return;
        };
        if !hw::weather::idle(&snap) {
            entry.last_idle_snap = None;
            return;
        }
        if entry.last_idle_snap.as_ref() != Some(&snap) {
            entry.last_idle_snap = Some(snap);
            return;
        }
        let first = &frames[0];
        let deg_on = first.degree != DegreeMode::Off;
        let Some(expected_snap) =
            hw::weather::draw(&state.profile, &snap, Some(&first.text), deg_on)
        else {
            entry.yield_display(now);
            return;
        };
        let first_secs = if frames.len() > 1 {
            WEATHER_PHASE_SECS
        } else {
            WEATHER_SHOW_SECS
        };
        entry.last_idle_snap = None;
        entry.showing = Some(WeatherShowing {
            saved_snap: snap,
            expected_snap,
            frames,
            frame_idx: 0,
            deg_on,
            phase_until: now + Duration::from_secs(first_secs),
        });
    }
}

// ---------------------------------------------------------------------------
// main
// ---------------------------------------------------------------------------

fn main() {
    // nosemgrep: rust.lang.security.args.args -- CLI flag parsing only, argv[0] is skipped
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args == ["--storage"] {
        println!("{}", storage::Storage::read().json());
        return;
    }
    let mut profile_path: Option<String> = None;
    let mut listen = DEFAULT_LISTEN.to_string();
    let mut dry_run = false;
    let mut check_clock = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--profile" => {
                i += 1;
                profile_path = args.get(i).cloned();
            }
            "--listen" => {
                i += 1;
                listen = args
                    .get(i)
                    .cloned()
                    .unwrap_or_else(|| DEFAULT_LISTEN.into());
            }
            "--dry-run" => dry_run = true,
            "--check-clock" => check_clock = true,
            "--version" | "-V" => {
                println!("station-hw {}", BUILD_VERSION);
                return;
            }
            other => {
                eprintln!("unknown arg: {other}");
                std::process::exit(2);
            }
        }
        i += 1;
    }
    let Some(profile_path) = profile_path else {
        eprintln!("usage: station-hw --profile <path> [--listen <addr:port>] [--dry-run]");
        std::process::exit(2);
    };

    // Fix #3 (CRITICAL): the listen address must parse as a SocketAddr.
    let listen_addr: SocketAddr = match listen.parse() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("invalid --listen address '{listen}': {e}");
            std::process::exit(2);
        }
    };

    init_logging(&TelemetryConfig {
        service: "station-hw".into(),
        version: BUILD_VERSION.into(),
        git_sha: option_env!("GIT_SHA").unwrap_or("dev").into(),
        device_id: std::env::var("STATION_DEVICE_ID").unwrap_or_else(|_| "unknown".into()),
        site: std::env::var("STATION_SITE").unwrap_or_else(|_| "home".into()),
    });

    let profile: DeviceProfile = match std::fs::read_to_string(&profile_path)
        .map_err(|e| e.to_string())
        .and_then(|s| DeviceProfile::from_toml(s.trim()).map_err(|e| e.to_string()))
    {
        Ok(p) => p,
        Err(e) => {
            eprintln!("profile {profile_path}: {e}");
            std::process::exit(1);
        }
    };

    if check_clock {
        let snap = hw::snapshot_clock(&profile);
        println!(
            "{}",
            json!({"readable":snap.is_some(),"idle_clock":snap.as_ref().is_some_and(hw::weather::idle)})
        );
        return;
    }
    if dry_run {
        if profile.model.trim().is_empty() {
            eprintln!("profile: empty model");
            std::process::exit(1);
        }
        println!("ok");
        return;
    }

    let token = std::env::var("STATION_HW_TOKEN")
        .ok()
        .filter(|t| !t.trim().is_empty());

    // Fix #3 (CRITICAL): fail closed — a non-loopback bind without a token
    // is refused outright (exit 2) before anything is spawned.
    if !listen_addr.ip().is_loopback() && token.is_none() {
        eprintln!(
            "refusing to bind non-loopback {listen_addr} without STATION_HW_TOKEN (fail-closed)"
        );
        std::process::exit(2);
    }

    let (prox_near, prox_far) = (
        profile.proximity_near_threshold,
        profile.proximity_far_threshold,
    );
    let state = Arc::new(AppState {
        profile: Arc::new(profile),
        arbiter: Mutex::new(ResourceArbiter::new()),
        ring: Mutex::default(),
        proximity: Mutex::new(ProximityDetector::with_thresholds(prox_near, prox_far)),
        metrics: MetricsRegistry::new(
            "station-hw",
            env!("CARGO_PKG_VERSION"),
            option_env!("GIT_SHA").unwrap_or("dev"),
        ),
        started_at: Instant::now(),
        ring_dark_baseline: Mutex::new(None),
        token,
        conns: Arc::new(AtomicUsize::new(0)),
        sunrise_gen: Arc::new(AtomicU64::new(0)),
        ambient_weather: Mutex::new(None),
        clock_sync_tracker: Mutex::new(ClockSyncTracker::new()),
    });

    let ticker_state = Arc::clone(&state);
    thread::spawn(move || ticker(ticker_state));

    if let Err(e) = serve(state, listen_addr) {
        tracing::error!(error = %e, "server failed");
        std::process::exit(1);
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn hint_switch_defaults_on_and_runtime_wins() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        assert!(hints_enabled(None, None));
        assert!(hints_enabled(None, Some("1")));
        assert!(hints_enabled(Some(OsStr::new("true")), Some("0")));
        assert!(!hints_enabled(None, Some("false")));
        assert!(!hints_enabled(Some(OsStr::new("0")), Some("1")));
        assert!(!hints_enabled(Some(OsStr::new("false")), None));
        assert!(!hints_enabled(Some(OsStr::new("yes")), Some("1")));
        assert!(!hints_enabled(Some(OsStr::new("")), None));
        assert!(!hints_enabled(Some(OsStr::from_bytes(b"\xff")), Some("1"),));
    }

    #[test]
    fn constant_time_bearer_auth() {
        assert!(constant_time_eq(b"aaaa", b"aaaa"));
        assert!(!constant_time_eq(b"aaaa", b"aaab"));
        assert!(!constant_time_eq(b"aaaa", b"aaa"));

        let mut h = HashMap::new();
        assert!(!bearer_ok(&h, "secret"));
        h.insert("authorization".into(), "Bearer secret".into());
        assert!(bearer_ok(&h, "secret"));
        assert!(!bearer_ok(&h, "secres")); // same length, wrong content
        assert!(!bearer_ok(&h, "secretx")); // length leak must still fail
    }

    #[test]
    fn clock_sync_tracker_redraw_debounce_and_periodic_flush() {
        let mk = |v: &str| hw::ClockSnapshot {
            leds: vec![
                ("p3".to_string(), v.to_string()),
                ("q3".to_string(), v.to_string()),
            ],
            max_brightness: v.parse().unwrap(),
        };

        let mut t = ClockSyncTracker::new();
        t.latched_ticks = 5;
        assert_eq!(
            t.observe(false, false, true, Some(mk("255")), true),
            (false, false)
        );
        assert_eq!(t.latched_ticks, 0);
        assert!(t.last_seen.is_none() && t.flushed_for.is_none());

        let (reset, flush) = t.observe(true, false, true, None, true);
        assert!(!reset && !flush);
        let (reset, _) = t.observe(true, false, true, None, true);
        assert!(reset);
        assert_eq!(t.latched_ticks, 0);

        let (reset, flush) = t.observe(true, false, false, Some(mk("255")), true);
        assert!(!reset && !flush);
        let (_, flush) = t.observe(true, false, false, Some(mk("255")), true);
        assert!(flush);

        for _ in 0..9 {
            let (_, flush) = t.observe(true, false, false, Some(mk("255")), true);
            assert!(!flush);
        }
        let (_, flush) = t.observe(true, false, false, Some(mk("255")), true);
        assert!(flush);

        let (_, flush) = t.observe(true, false, false, Some(mk("180")), true);
        assert!(!flush);
        let (_, flush) = t.observe(true, false, false, Some(mk("180")), true);
        assert!(flush);

        let (_, flush) = t.observe(true, false, false, Some(mk("255")), false);
        assert!(!flush);
        assert_eq!(t.unbalanced_ticks, 1);
        let (_, flush) = t.observe(true, false, false, Some(mk("255")), false);
        assert!(!flush);
        assert_eq!(t.unbalanced_ticks, 2);
        let (_, flush) = t.observe(true, false, false, Some(mk("255")), true);
        assert!(flush);
        assert_eq!(t.unbalanced_ticks, 0);

        let mut t2 = ClockSyncTracker::new();
        t2.observe(true, false, false, Some(mk("255")), true);
        for _ in 0..3 {
            let (_, flush) = t2.observe(true, false, false, Some(mk("255")), false);
            assert!(!flush);
        }
        assert_eq!(t2.unbalanced_ticks, 3);

        let (reset, flush) = t2.observe(true, true, true, Some(mk("255")), true);
        assert!(!reset && !flush);
        assert!(t2.last_seen.is_none() && t2.flushed_for.is_none());
        assert_eq!(t2.steady_ticks, 0);
        assert_eq!(t2.unbalanced_ticks, 0);

        let (reset, flush) = t2.observe(true, false, false, None, true);
        assert!(!reset && !flush);
        assert!(t2.last_seen.is_none());
    }

    #[test]
    fn parses_http_request() {
        let raw = "POST /v1/command HTTP/1.1\r\nHost: station\r\n\
                   Authorization: Bearer t\r\nContent-Length: 9\r\n\r\n{\"cmd\": 1}";
        let req = parse_request(raw.as_bytes()).expect("parse");
        assert_eq!(req.method, "POST");
        assert_eq!(req.path, "/v1/command");
        assert!(req
            .headers
            .get("authorization")
            .map(String::as_str)
            .is_some());
        assert_eq!(
            req.headers.get("content-length").map(String::as_str),
            Some("9")
        );
        assert_eq!(String::from_utf8_lossy(&req.body), "{\"cmd\": 1}");
        assert!(parse_request(b"garbage").is_none());
    }

    #[test]
    fn content_length_parsing() {
        assert_eq!(
            content_length("POST /v1/command HTTP/1.1\r\nContent-Length: 42\r\n\r\n"),
            42
        );
        assert_eq!(content_length("GET / HTTP/1.1\r\n\r\n"), 0);
        assert_eq!(
            content_length("POST / HTTP/1.1\r\nContent-Length: junk\r\n\r\n"),
            0
        );
    }

    #[test]
    fn proximity_hysteresis() {
        // MEDIUM fix: near >= 900, far <= 700, no chatter in between.
        let mut d = ProximityDetector::new();
        assert!(!d.observe(500)); // idle
        assert!(d.observe(1000)); // rising edge -> true
        assert!(!d.observe(1000)); // no repeated edges while near
        assert!(!d.observe(800)); // between thresholds: stays near, no edge
        assert!(!d.observe(750));
        assert!(!d.observe(650)); // <= 700: drops back to far
        assert!(d.observe(950)); // rising edge possible again
    }

    #[test]
    fn proximity_custom_thresholds() {
        let d = ProximityDetector::with_thresholds(Some(18_000), Some(10_000));
        assert_eq!(d.near_at, 18_000);
        assert_eq!(d.far_at, 10_000);
        assert!(!d.near);
        let mut d = ProximityDetector::with_thresholds(Some(18_000), Some(10_000));
        assert!(!d.observe(12_000));
        assert!(d.observe(18_000));
        assert!(!d.observe(14_000));

        let d = ProximityDetector::with_thresholds(None, None);
        assert_eq!(d.near_at, NEAR_THRESHOLD);
        assert_eq!(d.far_at, FAR_THRESHOLD);
    }

    #[test]
    fn proximity_invalid_thresholds_fall_back() {
        let d = ProximityDetector::with_thresholds(Some(500), Some(900));
        assert_eq!(d.near_at, NEAR_THRESHOLD);
        assert_eq!(d.far_at, FAR_THRESHOLD);
        let d = ProximityDetector::with_thresholds(Some(900), Some(900));
        assert_eq!(d.near_at, NEAR_THRESHOLD);

        let d = ProximityDetector::with_thresholds(Some(0), Some(0));
        assert_eq!(d.near_at, NEAR_THRESHOLD);
        let d = ProximityDetector::with_thresholds(Some(-5), Some(-10));
        assert_eq!(d.near_at, NEAR_THRESHOLD);

        let d = ProximityDetector::with_thresholds(Some(18_000), None);
        assert_eq!(d.near_at, 18_000);
        assert_eq!(d.far_at, FAR_THRESHOLD);
    }

    #[test]
    fn sunrise_duration_clamped() {
        // Fix #6 sanity: the clamp constants are sane.
        assert_eq!(SUNRISE_MAX_SECS, 10800);
        const { assert!(SUNRISE_MAX_SECS <= 3 * 3600) };
    }

    #[test]
    fn conn_guard_decrements_on_panic() {
        let conns = Arc::new(AtomicUsize::new(1));
        let guard = ConnGuard(Arc::clone(&conns));
        let h = thread::spawn(move || {
            let _guard = guard;
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                panic!("handler boom");
            }));
        });
        let _ = h.join();
        assert_eq!(conns.load(Ordering::Acquire), 0);
    }

    #[test]
    fn ticker_recovers_from_panic() {
        let count = Arc::new(AtomicUsize::new(0));
        let tick = {
            let count = Arc::clone(&count);
            move || {
                if count.fetch_add(1, Ordering::AcqRel) == 0 {
                    panic!("first tick explodes");
                }
            }
        };
        for _ in 0..3 {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(&tick));
        }
        assert_eq!(count.load(Ordering::Acquire), 3);
    }

    #[test]
    fn lk_recovers_from_poison() {
        // Fix #8: lk() hands back a usable guard even when poisoned.
        let m = Arc::new(Mutex::new(5u32));
        let m2 = Arc::clone(&m);
        let handle = thread::spawn(move || {
            let _guard = m2.lock().unwrap();
            panic!("poison on purpose");
        });
        let _ = handle.join();
        assert!(m.lock().is_err()); // poisoned
        assert_eq!(*lk(&m), 5); // but lk() recovers
    }
}
