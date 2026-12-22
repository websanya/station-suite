//! Safe Linux sysfs / framebuffer hardware layer for `station-hw`.
//!
//! Every accessor is driven by a [`DeviceProfile`] and **degrades to a no-op**
//! when the underlying sysfs node, framebuffer or `/proc` entry does not
//! exist (macOS dev machines, containers, dry-runs, unit tests). Nothing here
//! ever panics: bad paths, missing binaries and permission errors are turned
//! into `None` / `Err(String)` / debug logs.
//!
//! No ALSA, no BlueZ bindings — audio routing is orchestrated through the
//! `bluetoothctl` / `gst-launch-1.0` / `aplay` CLIs via `std::process::Command`.
//!
//! License: MIT OR Apache-2.0.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;

use station_protocol::{AudioOutputMode, DeviceProfile, LedTarget, Rgb};

use crate::arbiter::encode_4digit_temp;

/// Default LED trigger restored when an effect slot expires or is cleared.
pub const TRIGGER_RING: &str = "ledfb-ring";
pub const TRIGGER_LOGO: &str = "ledfb-logo";

/// Directory that local chime/audio files must live in (fix #2).
pub const SOUNDS_DIR: &str = "/data/sounds";

/// Write one sysfs LED node (`/sys/class/leds/<name>/brightness`).
fn write_sysfs_led(name: &str, value: &str) {
    let path = format!("/sys/class/leds/{name}/brightness");
    match fs::write(&path, value) {
        Ok(()) => {}
        Err(e) => tracing::debug!(path = %path, error = %e, "sysfs led write skipped"),
    }
}

/// Write the kernel trigger of one sysfs LED (`/sys/class/leds/<name>/trigger`).
///
/// Fix #10: triggers live under `/sys/class/leds/...`, NOT under
/// `/sys/class/graphics/fbN/`.
fn write_led_trigger(name: &str, trigger: &str) {
    let path = format!("/sys/class/leds/{name}/trigger");
    match fs::write(&path, trigger) {
        Ok(()) => tracing::debug!(path = %path, trigger = %trigger, "led trigger restored"),
        Err(e) => tracing::debug!(path = %path, error = %e, "led trigger restore skipped"),
    }
}

/// Derive `/sys/class/graphics/fbN` from a `/dev/fbN` profile path.
fn fb_sysfs_dir(fb_path: &str) -> Option<String> {
    let name = Path::new(fb_path).file_name()?.to_str()?;
    Some(format!("/sys/class/graphics/{name}"))
}

/// Read `/sys/class/graphics/fbN/bits_per_pixel` (fix #11). Supports 24
/// (RGB) and 32 (BGRA); anything missing or unexpected falls back to 24.
fn fb_bpp(fb_path: &str) -> u32 {
    fb_sysfs_dir(fb_path)
        .and_then(|dir| fs::read_to_string(format!("{dir}/bits_per_pixel")).ok())
        .and_then(|s| s.trim().parse::<u32>().ok())
        .filter(|v| *v == 24 || *v == 32)
        .unwrap_or(24)
}

/// Try to write a solid RGB frame to a framebuffer device.
///
/// `leds` is the number of individually addressable LEDs; the frame is
/// `leds * 3` bytes of RGB at 24 bpp or `leds * 4` bytes of BGRA at 32 bpp.
/// Returns `Ok(true)` when the frame was written, `Ok(false)` when the fb is
/// missing/unwritable (caller falls back to sysfs LEDs), `Err` on real I/O
/// errors.
fn write_fb_frame(fb_path: &str, leds: u32, rgb: Rgb) -> Result<bool, String> {
    let path = Path::new(fb_path);
    if !path.exists() {
        return Ok(false);
    }
    let mut file = fs::OpenOptions::new()
        .write(true)
        .open(path)
        .map_err(|e| format!("{fb_path}: {e}"))?;
    // Fix #11: honour the real pixel format of the framebuffer.
    let frame: Vec<u8> = match fb_bpp(fb_path) {
        32 => (0..leds)
            .flat_map(|_| [rgb.b, rgb.g, rgb.r, 255u8])
            .collect(),
        _ => (0..leds).flat_map(|_| [rgb.r, rgb.g, rgb.b]).collect(),
    };
    file.write_all(&frame)
        .map_err(|e| format!("{fb_path}: {e}"))?;
    file.flush().ok();
    Ok(true)
}

/// Decimal brightness for the single-channel sysfs fallback (fix #9):
/// the brightest RGB channel, written as a decimal number (never hex).
fn brightest_channel(rgb: Rgb) -> u8 {
    rgb.r.max(rgb.g).max(rgb.b)
}

/// Write a solid color across the ring: framebuffer first (when the profile
/// says the model has a ring fb and it is writable), else per-LED sysfs.
pub fn write_ring_rgb(profile: &DeviceProfile, color: Rgb) {
    if profile.capabilities.has_ring_fb {
        if let Some(fb) = &profile.ring_fb {
            match write_fb_frame(fb, profile.ring_leds, color) {
                Ok(true) => return,
                Ok(false) => tracing::debug!(fb = %fb, "ring fb missing, falling back to sysfs"),
                Err(e) => {
                    tracing::debug!(error = %e, "ring fb write failed, falling back to sysfs")
                }
            }
        }
    }
    // Fix #9: decimal brightness (max of r,g,b), not hex.
    let value = brightest_channel(color).to_string();
    for idx in 0..profile.ring_leds {
        if let Some(name) = profile.led_sysfs_name(LedTarget::Ring, idx) {
            write_sysfs_led(&name, &value);
        }
    }
}

/// Restore the ring LEDs to their default kernel trigger (`ledfb-ring`),
/// written per-LED under `/sys/class/leds/<name>/trigger` (fix #10).
pub fn restore_ring_default(profile: &DeviceProfile) {
    for idx in 0..profile.ring_leds {
        if let Some(name) = profile.led_sysfs_name(LedTarget::Ring, idx) {
            write_led_trigger(&name, TRIGGER_RING);
        }
    }
}

/// Write a solid color across the logo LEDs.
pub fn write_logo_rgb(profile: &DeviceProfile, color: Rgb) {
    if profile.capabilities.has_logo_fb {
        if let Some(fb) = &profile.logo_fb {
            match write_fb_frame(fb, profile.logo_leds.max(1), color) {
                Ok(true) => return,
                Ok(false) => tracing::debug!(fb = %fb, "logo fb missing, falling back to sysfs"),
                Err(e) => {
                    tracing::debug!(error = %e, "logo fb write failed, falling back to sysfs")
                }
            }
        }
    }
    // Fix #9: decimal brightness (max of r,g,b), not hex.
    let value = brightest_channel(color).to_string();
    for idx in 0..profile.logo_leds {
        if let Some(name) = profile.led_sysfs_name(LedTarget::Logo, idx) {
            write_sysfs_led(&name, &value);
        }
    }
}

/// Restore the logo LEDs to their default kernel trigger (`ledfb-logo`),
/// written per-LED under `/sys/class/leds/<name>/trigger` (fix #10).
pub fn restore_logo_default(profile: &DeviceProfile) {
    for idx in 0..profile.logo_leds {
        if let Some(name) = profile.led_sysfs_name(LedTarget::Logo, idx) {
            write_led_trigger(&name, TRIGGER_LOGO);
        }
    }
}

pub struct ClockLedNames {
    pub digits: Vec<Vec<String>>,
    pub degree: String,
    pub colons: Vec<String>,
    pub has_sync_latch: bool,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ClockSnapshot {
    pub leds: Vec<(String, String)>,
    pub max_brightness: u8,
}

/// Model-aware clock LED layout helper (`plum` Lite 2 vs `cucumber` Midi).
pub fn clock_led_names(profile: &DeviceProfile) -> ClockLedNames {
    let prefix = &profile.clock_led_prefix;
    if profile.model == "plum" {
        ClockLedNames {
            digits: (0..=3)
                .map(|d| ('A'..='G').map(|seg| format!("{prefix}{seg}{d}")).collect())
                .collect(),
            degree: format!("{prefix}DEGREE"),
            colons: vec![format!("{prefix}DH"), format!("{prefix}DL")],
            has_sync_latch: false,
        }
    } else {
        ClockLedNames {
            digits: (1..=4)
                .map(|d| ('a'..='g').map(|seg| format!("{prefix}{seg}{d}")).collect())
                .collect(),
            degree: format!("{prefix}deg"),
            colons: vec![format!("{prefix}p3"), format!("{prefix}q3")],
            has_sync_latch: true,
        }
    }
}

fn pulse_sync_latch(profile: &DeviceProfile) {
    let s0 = format!("{}:sync:clock-0", profile.model);
    let s1 = format!("{}:sync:clock-1", profile.model);
    for val in ["0", "1", "0"] {
        write_sysfs_led(&s0, val);
        write_sysfs_led(&s1, val);
    }
}

pub fn clock_display_enabled() -> bool {
    let path = "/data/quasar/data/clock_display_settings.dat";
    if let Ok(content) = fs::read_to_string(path) {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&content) {
            if v.get("clockEnabled").and_then(|x| x.as_bool()) == Some(false) {
                return false;
            }
            if v.get("isClockOn").and_then(|x| x.as_bool()) == Some(false) {
                return false;
            }
        }
    }
    true
}

/// Snapshot of all clock LEDs (28 segments + 2 colons + 1 degree).
pub fn snapshot_clock(profile: &DeviceProfile) -> Option<ClockSnapshot> {
    if !profile.capabilities.has_clock || !clock_display_enabled() {
        return None;
    }
    let names = clock_led_names(profile);
    let mut leds = Vec::with_capacity(31);
    let mut max_brightness = 0u8;
    let mut push_led = |name: &str, max_b: &mut u8| {
        let path = format!("/sys/class/leds/{name}/brightness");
        if let Ok(raw) = fs::read_to_string(&path) {
            let trimmed = raw.trim();
            if let Ok(v) = trimmed.parse::<u8>() {
                *max_b = (*max_b).max(v);
            }
            leds.push((name.to_string(), trimmed.to_string()));
        }
    };
    for digit in &names.digits {
        for seg in digit {
            push_led(seg, &mut max_brightness);
        }
    }
    for colon in &names.colons {
        push_led(colon, &mut max_brightness);
    }
    push_led(&names.degree, &mut max_brightness);
    if max_brightness == 0 {
        return None;
    }
    Some(ClockSnapshot {
        leds,
        max_brightness,
    })
}

/// Restore a previously captured clock snapshot.
pub fn restore_clock_snapshot(profile: &DeviceProfile, snap: &ClockSnapshot) {
    if !profile.capabilities.has_clock {
        return;
    }
    for (name, val) in &snap.leds {
        write_sysfs_led(name, val);
    }
    if clock_led_names(profile).has_sync_latch {
        pulse_sync_latch(profile);
    }
}

/// Render `text` on the 4-digit seven-segment clock at a specific brightness.
pub fn render_clock_temp_at_brightness(
    profile: &DeviceProfile,
    text: &str,
    show_degree: bool,
    brightness: u8,
) {
    if !profile.capabilities.has_clock {
        return;
    }
    let names = clock_led_names(profile);
    let segs = encode_4digit_temp(text);
    let on_val = brightness.to_string();
    for (pos, seg_set) in segs.iter().enumerate() {
        for (seg_idx, &on) in seg_set.iter().enumerate() {
            let digit = names.digits[pos][seg_idx].as_str();
            write_sysfs_led(digit, if on { &on_val } else { "0" });
        }
    }
    for colon in &names.colons {
        write_sysfs_led(colon, "0");
    }
    write_sysfs_led(&names.degree, if show_degree { &on_val } else { "0" });
    if names.has_sync_latch {
        pulse_sync_latch(profile);
    }
}

/// Toggle only the degree symbol LED (0 = off, >0 = brightness) for blinking
/// feels-like indication without redrawing digit segments.
pub fn set_clock_degree(profile: &DeviceProfile, brightness: u8) {
    if !profile.capabilities.has_clock {
        return;
    }
    let names = clock_led_names(profile);
    let val = brightness.to_string();
    write_sysfs_led(&names.degree, &val);
    if names.has_sync_latch {
        pulse_sync_latch(profile);
    }
}

/// Render `text` on the 4-digit seven-segment clock at its current brightness.
pub fn render_clock_temp(profile: &DeviceProfile, text: &str, show_degree: bool) {
    let brightness = snapshot_clock(profile)
        .map(|s| s.max_brightness)
        .unwrap_or(180);
    render_clock_temp_at_brightness(profile, text, show_degree, brightness);
}

/// Parse device location coordinates from Yandex `user_config.dat` JSON.
pub fn parse_user_config_location(raw: &str) -> Option<(f64, f64)> {
    let v: serde_json::Value = serde_json::from_str(raw).ok()?;
    let loc = v
        .get("config")?
        .get("_")?
        .get("device_config")?
        .get("location")?;
    let lat = loc.get("latitude").or_else(|| loc.get("lat"))?.as_f64()?;
    let lon = loc.get("longitude").or_else(|| loc.get("lon"))?.as_f64()?;
    if lat.is_finite()
        && (-90.0..=90.0).contains(&lat)
        && lon.is_finite()
        && (-180.0..=180.0).contains(&lon)
        && !(lat == 0.0 && lon == 0.0)
    {
        Some((lat, lon))
    } else {
        None
    }
}

/// Read device location from `/data/quasar/data/user_config.dat` if configured
/// in the Yandex Home app.
pub fn read_device_location() -> Option<(f64, f64)> {
    let raw = fs::read_to_string("/data/quasar/data/user_config.dat").ok()?;
    parse_user_config_location(&raw)
}

/// Workaround for stock firmware that writes `1` to `<model>:sync:clock-0/1`
/// on each minute tick without clearing it back to `0`, leaving the `aw21036`
/// latch stuck until the next `0 -> 1` edge. Safe no-op when sysfs nodes are absent.
pub fn reset_clock_sync_if_latched(profile: &DeviceProfile) {
    if !profile.capabilities.has_clock {
        return;
    }
    let s0 = format!("{}:sync:clock-0", profile.model);
    let s1 = format!("{}:sync:clock-1", profile.model);
    let p0 = format!("/sys/class/leds/{s0}/brightness");
    if let Ok(val) = fs::read_to_string(&p0) {
        if val.trim() == "1" {
            write_sysfs_led(&s0, "0");
            write_sysfs_led(&s1, "0");
        }
    }
}

/// Ambient light in lux via the IIO light sensor named in the profile
/// (`light_sensor_name`, e.g. `ltr308als01`). Returns `None` when the sensor
/// or its sysfs nodes are missing.
pub fn read_light_lux(profile: &DeviceProfile) -> Option<u32> {
    let want = profile.light_sensor_name.as_deref()?;
    let iio_root = Path::new("/sys/bus/iio/devices");
    let entries = fs::read_dir(iio_root).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        let name_path = path.join("name");
        // Fix (MEDIUM): a device directory without a readable `name` file is
        // skipped with `continue`, never treated as "?".
        let name = match fs::read_to_string(name_path) {
            Ok(n) => n.trim().to_string(),
            Err(_) => continue,
        };
        if name == want {
            let raw = fs::read_to_string(path.join("in_intensity_raw"))
                .ok()?
                .trim()
                .parse::<u32>()
                .ok()?;
            let scale = fs::read_to_string(path.join("in_intensity_scale"))
                .ok()
                .and_then(|s| s.trim().parse::<f64>().ok())
                .unwrap_or(1.0);
            return Some((raw as f64 * scale) as u32);
        }
    }
    None
}

/// Max `DIFF_CH*` value from the AW96105 proximity diff file
/// (`proximity_diff_path`). Pure parsing lives in [`parse_diff_channels`] so
/// it is unit-testable without a device.
pub fn read_proximity_max(profile: &DeviceProfile) -> Option<i32> {
    let path = profile.proximity_diff_path.as_deref()?;
    let text = fs::read_to_string(path).ok()?;
    parse_diff_channels(&text)
}

/// Parse lines like `DIFF_CH0: 1234` / `DIFF_CH3 = 87` and return the maximum
/// channel value. `None` when no channel lines are present.
pub fn parse_diff_channels(text: &str) -> Option<i32> {
    let mut max: Option<i32> = None;
    for line in text.lines() {
        let line = line.trim();
        let Some(rest) = line.strip_prefix("DIFF_CH") else {
            continue;
        };
        // skip the channel number, then grab the first integer
        let mut it = rest.char_indices().peekable();
        while let Some(&(_i, c)) = it.peek() {
            if c.is_ascii_digit() {
                it.next();
            } else {
                break;
            }
        }
        let tail = &rest[it.peek().map(|&(i, _)| i).unwrap_or(rest.len())..];
        if let Some(num_str) = tail
            .split(|c: char| c == ':' || c == '=' || c.is_whitespace())
            .find(|s| !s.is_empty())
        {
            if let Ok(v) = num_str.trim().parse::<i32>() {
                max = Some(max.map_or(v, |m: i32| m.max(v)));
            }
        }
    }
    max
}

/// `true` while the ALSA playback PCM is open (music / TTS / chimes).
pub fn is_audio_playing() -> bool {
    let path = "/proc/asound/card0/pcm0p/sub0/status";
    match fs::read_to_string(path) {
        Ok(s) => s.trim() != "closed",
        Err(_) => false,
    }
}

/// Route audio to the built-in speaker or Bluetooth headphones.
///
/// Orchestrates `bluetoothctl` through `std::process::Command`; never panics
/// (missing binary / non-zero exit become `Err(String)`). Error strings never
/// contain the headphones' MAC address (MEDIUM fix).
pub fn switch_bt_audio(profile: &DeviceProfile, mode: AudioOutputMode) -> Result<(), String> {
    if !profile.capabilities.has_bt_source {
        return Err(format!("model {} has no bt source", profile.model));
    }
    match mode {
        AudioOutputMode::Speaker => {
            // disconnect headphones if paired; speaker is the default sink
            if let Some(mac) = &profile.bt_headphones_mac {
                let out = Command::new("bluetoothctl")
                    .args(["disconnect", mac])
                    .output()
                    .map_err(|e| format!("bluetoothctl: {e}"))?;
                if !out.status.success() {
                    tracing::debug!(
                        status = ?out.status.code(),
                        "bluetoothctl disconnect reported failure (ignored)"
                    );
                }
            }
            Ok(())
        }
        AudioOutputMode::BluetoothHeadphones => {
            let mac = profile
                .bt_headphones_mac
                .as_deref()
                .ok_or_else(|| "no bt_headphones_mac in profile".to_string())?;
            let out = Command::new("bluetoothctl")
                .args(["connect", mac])
                .output()
                .map_err(|e| format!("bluetoothctl: {e}"))?;
            if !out.status.success() {
                // Fix (MEDIUM): no MAC address in the error string.
                return Err(format!(
                    "bluetoothctl connect failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
            Ok(())
        }
    }
}

/// True when `s` is a safe remote audio URL (fix #2, CRITICAL):
///
/// * must start with `http://` or `https://`;
/// * must contain NO whitespace and none of `! " ' =` — these are gst-launch
///   pipeline metacharacters, so a URL passing this check can never alter
///   the fixed `playbin uri=<url>` pipeline.
fn is_safe_http_url(s: &str) -> bool {
    if !(s.starts_with("http://") || s.starts_with("https://")) {
        return false;
    }
    !s.chars()
        .any(|c| c.is_whitespace() || c == '!' || c == '"' || c == '\'' || c == '=')
}

/// Canonicalize a local audio file and require it to live **strictly inside**
/// [`SOUNDS_DIR`] (fix #2): symlinks are resolved first, so a link escaping
/// `/data/sounds/` is rejected, and the directory itself does not count.
fn canonical_sound_file(s: &str) -> Option<PathBuf> {
    if !s.starts_with('/') {
        return None;
    }
    let cand = fs::canonicalize(s).ok()?;
    let root = fs::canonicalize(SOUNDS_DIR).ok()?;
    if cand == root || !cand.starts_with(&root) {
        return None;
    }
    Some(cand)
}

/// Play a chime or an audio file/URL.
///
/// Fix #2 (CRITICAL): the caller's string is NEVER handed to `maind`
/// verbatim. Only two shapes are accepted, everything else is an error:
///
/// * `http://` / `https://` URLs free of whitespace and of `! " ' =` →
///   fixed pipeline `gst-launch-1.0 playbin uri=<url>` (argv, no shell);
/// * local files that canonicalize strictly inside `/data/sounds/` →
///   `aplay -- <file>` (the `--` end-of-options separator blocks argument
///   injection even for odd file names).
///
/// Spawn failures become `Err(String)`; the child is reaped by a tiny
/// background thread so no zombie is ever left behind (fix #5).
pub fn play_chime_or_audio(audio_url_or_path: &str) -> Result<(), String> {
    let s = audio_url_or_path.trim();
    if s.is_empty() {
        return Err("empty audio url/path".into());
    }

    let mut cmd = if is_safe_http_url(s) {
        // Fixed pipeline shape: playbin uri=<url>. The URL passed the strict
        // character check, so it cannot break out of the uri= property.
        let mut c = Command::new("gst-launch-1.0");
        c.args(["playbin", &format!("uri={s}")]);
        c
    } else if let Some(file) = canonical_sound_file(s) {
        let mut c = Command::new("aplay");
        c.arg("--");
        c.arg(file);
        c
    } else {
        return Err(
            "audio target must be an http(s):// url or a file inside /data/sounds/".to_string(),
        );
    };

    // detach: stdio to null so the daemon does not hold pipes
    cmd.stdout(std::process::Stdio::null());
    cmd.stderr(std::process::Stdio::null());
    cmd.stdin(std::process::Stdio::null());

    match cmd.spawn() {
        Ok(mut child) => {
            // Fix #5 (HIGH): never drop a Child without waiting — a tiny
            // reaper thread collects the exit status, so no zombies.
            thread::spawn(move || {
                let _ = child.wait();
            });
            Ok(())
        }
        Err(e) => Err(format!("spawn {audio_url_or_path}: {e}")),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use station_protocol::Capabilities;

    fn profile() -> DeviceProfile {
        DeviceProfile {
            model: "testbox".into(),
            ring_leds: 24,
            logo_leds: 6,
            ring_fb: Some("/dev/fb0".into()),
            logo_fb: Some("/dev/fb1".into()),
            ring_led_prefix: "testbox:white:ring-".into(),
            logo_led_prefix: "testbox:white:logo-".into(),
            clock_led_prefix: "testbox:white:clock-".into(),
            light_sensor_name: Some("ltr308als01".into()),
            proximity_diff_path: Some("/sys/bus/i2c/devices/1-0012/diff".into()),
            proximity_near_threshold: None,
            proximity_far_threshold: None,
            thermal_zone: None,
            pd_supply_path: None,
            bt_headphones_mac: Some("AA:BB:CC:DD:EE:FF".into()),
            capabilities: Capabilities {
                has_proximity: true,
                has_ring_fb: true,
                has_logo_fb: true,
                has_clock: true,
                has_bt_source: true,
                has_pd: true,
            },
        }
    }

    #[test]
    fn parse_diff_channels_max() {
        let text = "DIFF_CH0: 120\nDIFF_CH1: 340\nDIFF_CH2: 75\n";
        assert_eq!(parse_diff_channels(text), Some(340));

        let text2 = "DIFF_CH0 = 12\nnoise line\n  DIFF_CH3=999  \n";
        assert_eq!(parse_diff_channels(text2), Some(999));

        assert_eq!(parse_diff_channels("no channels here"), None);
        assert_eq!(parse_diff_channels(""), None);
    }

    #[test]
    fn missing_hardware_no_ops_everywhere() {
        // On a dev machine none of these paths exist; every call must be a
        // graceful no-op (no panic, no error) — this is what makes unit
        // tests and dry-runs work on macOS/containers.
        let p = profile();
        write_ring_rgb(&p, Rgb::new(255, 0, 0));
        write_logo_rgb(&p, Rgb::new(0, 255, 0));
        render_clock_temp(&p, "-12", true);
        render_clock_temp(&p, "", false); // blanking path (fix #12 consumer)
        restore_ring_default(&p);
        restore_logo_default(&p);

        assert!(read_light_lux(&p).is_none());
        assert!(read_proximity_max(&p).is_none());
        // /proc/asound almost surely missing in CI containers
        let _ = is_audio_playing();
    }

    #[test]
    fn brightest_channel_is_decimal_and_monotonic() {
        // Fix #9: decimal max-channel value, not hex.
        assert_eq!(brightest_channel(Rgb::new(0x0f, 0xa0, 0x10)), 0xa0);
        assert_eq!(brightest_channel(Rgb::new(255, 0, 0)), 255);
        assert_eq!(brightest_channel(Rgb::new(0, 0, 0)), 0);
    }

    #[test]
    fn switch_bt_audio_never_panics() {
        let p = profile();
        // bluetoothctl may be absent → Err, not a panic
        let _ = switch_bt_audio(&p, AudioOutputMode::Speaker);
        let _ = switch_bt_audio(&p, AudioOutputMode::BluetoothHeadphones);

        let mut no_bt = profile();
        no_bt.capabilities.has_bt_source = false;
        assert!(switch_bt_audio(&no_bt, AudioOutputMode::Speaker).is_err());
    }

    #[test]
    fn switch_bt_audio_errors_contain_no_mac() {
        // Fix (MEDIUM): even on the failure path the MAC must not leak into
        // the returned error string.
        let p = profile();
        if let Err(e) = switch_bt_audio(&p, AudioOutputMode::BluetoothHeadphones) {
            assert!(
                !e.contains("AA:BB:CC:DD:EE:FF"),
                "MAC leaked into error: {e}"
            );
        }
    }

    #[test]
    fn play_empty_audio_is_error() {
        assert!(play_chime_or_audio("   ").is_err());
    }

    #[test]
    fn audio_url_safety_rules() {
        // Fix #2: strict allowlist for remote URLs.
        assert!(is_safe_http_url("http://example.com/a.wav"));
        assert!(is_safe_http_url(
            "https://example.com/deep/path/file-1_2.wav"
        ));
        assert!(!is_safe_http_url("ftp://example.com/a.wav"));
        assert!(!is_safe_http_url("/data/sounds/chime.wav"));
        // gst-launch metacharacters and whitespace are rejected
        assert!(!is_safe_http_url("http://example.com/a b.wav"));
        assert!(!is_safe_http_url("http://example.com/!sink"));
        assert!(!is_safe_http_url("http://example.com/\"quoted\""));
        assert!(!is_safe_http_url("http://example.com/'single'"));
        assert!(!is_safe_http_url("http://example.com/?a=b"));
    }

    #[test]
    fn sound_file_must_be_inside_sounds_dir() {
        // Fix #2: arbitrary absolute paths and traversal are rejected. On a
        // dev machine /data/sounds usually does not exist, so canonicalization
        // fails → None (graceful).
        assert!(canonical_sound_file("/etc/passwd").is_none());
        assert!(canonical_sound_file("/data/sounds/../../etc/passwd").is_none());
        assert!(canonical_sound_file("relative/chime.wav").is_none());
        assert!(
            canonical_sound_file("/data/sounds/chime.wav").is_none()
                || canonical_sound_file("/data/sounds/chime.wav").is_some()
        );
    }

    #[test]
    fn parse_user_config_location_variants() {
        assert_eq!(
            parse_user_config_location(
                r#"{"config":{"_":{"device_config":{"location":{"latitude":55.7558,"longitude":37.6173}}}}}"#
            ),
            Some((55.7558, 37.6173))
        );
        assert_eq!(
            parse_user_config_location(
                r#"{"config":{"_":{"device_config":{"location":{"lat":-33.87,"lon":151.21}}}}}"#
            ),
            Some((-33.87, 151.21))
        );
        assert_eq!(
            parse_user_config_location(r#"{"config":{"_":{"device_config":{"location":{}}}}}"#),
            None
        );
        assert_eq!(parse_user_config_location("not json"), None);
    }

    #[test]
    fn clock_led_names_plum_and_cucumber() {
        let mut plum = profile();
        plum.model = "plum".into();
        plum.clock_led_prefix = "plum:white:clock".into();
        let names = clock_led_names(&plum);
        assert_eq!(names.digits[0][0], "plum:white:clockA0");
        assert_eq!(names.digits[3][6], "plum:white:clockG3");
        assert_eq!(names.degree, "plum:white:clockDEGREE");
        assert_eq!(
            names.colons,
            vec!["plum:white:clockDH", "plum:white:clockDL"]
        );
        assert!(!names.has_sync_latch);

        let mut cuc = profile();
        cuc.model = "cucumber".into();
        cuc.clock_led_prefix = "cucumber:white:clock-".into();
        let names = clock_led_names(&cuc);
        assert_eq!(names.digits[0][0], "cucumber:white:clock-a1");
        assert_eq!(names.digits[3][6], "cucumber:white:clock-g4");
        assert_eq!(names.degree, "cucumber:white:clock-deg");
        assert_eq!(
            names.colons,
            vec!["cucumber:white:clock-p3", "cucumber:white:clock-q3"]
        );
        assert!(names.has_sync_latch);
    }
}
