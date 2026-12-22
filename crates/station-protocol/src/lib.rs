//! station-protocol
//!
//! Clean, strongly-typed protocol types shared between the station
//! controller, companion services and telemetry collectors.
//!
//! All types are `serde`-serializable; device profiles additionally round-trip
//! through TOML (see the `profiles/` directory at the workspace root).
//!
//! License: MIT OR Apache-2.0.

use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// Priority
// ---------------------------------------------------------------------------

/// Scheduling priority for device effects. Higher numeric value wins.
///
/// Declaration order matches ascending wire values; `Ord` is derived, so
/// comparisons follow the numeric ordering below.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub enum Priority {
    #[serde(rename = "clock")]
    Clock = 10,
    #[serde(rename = "nightlight")]
    Nightlight = 20,
    #[serde(rename = "weather")]
    Weather = 30,
    #[serde(rename = "pager")]
    #[default]
    Pager = 40,
    #[serde(rename = "reminder")]
    Reminder = 50,
    #[serde(rename = "alarm")]
    Alarm = 60,
    #[serde(rename = "emergency")]
    Emergency = 100,
}

impl Priority {
    /// Numeric wire value of this priority.
    pub const fn as_u16(self) -> u16 {
        self as u16
    }

    /// Parse a priority from its numeric wire value.
    pub const fn from_u16(value: u16) -> Option<Priority> {
        match value {
            10 => Some(Priority::Clock),
            20 => Some(Priority::Nightlight),
            30 => Some(Priority::Weather),
            40 => Some(Priority::Pager),
            50 => Some(Priority::Reminder),
            60 => Some(Priority::Alarm),
            100 => Some(Priority::Emergency),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// Colors
// ---------------------------------------------------------------------------

/// 8-bit RGB color.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    /// Hex string like `ff8800` (no leading `#`).
    pub fn to_hex(&self) -> String {
        format!("{:02x}{:02x}{:02x}", self.r, self.g, self.b)
    }

    /// Parse a hex color like `ff8800`, `#ff8800` or `f80`.
    pub fn from_hex(s: &str) -> Option<Rgb> {
        let s = s.trim().trim_start_matches('#');
        let expanded = if s.len() == 3 {
            let mut out = String::with_capacity(6);
            for c in s.chars() {
                out.push(c);
                out.push(c);
            }
            out
        } else {
            s.to_string()
        };
        if expanded.len() != 6 {
            return None;
        }
        Rgb::from_u32(u32::from_str_radix(&expanded, 16).ok()?)
    }

    pub const fn from_u32(v: u32) -> Option<Rgb> {
        if v > 0x00FF_FFFF {
            return None;
        }
        Some(Self {
            r: (v >> 16) as u8,
            g: (v >> 8) as u8,
            b: v as u8,
        })
    }
}

// ---------------------------------------------------------------------------
// LED requests
// ---------------------------------------------------------------------------

/// Physical LED target on the device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LedTarget {
    #[serde(rename = "ring")]
    Ring,
    #[serde(rename = "logo")]
    Logo,
}

/// Request to render a color pattern on the LED ring or logo.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LedRequest {
    pub target: LedTarget,
    pub color: Rgb,
    pub priority: Priority,
    /// Time-to-live in seconds; the effect expires after this long.
    pub ttl_secs: u64,
    /// Whether to pulse the effect instead of holding it steady.
    pub pulse: bool,
}

// ---------------------------------------------------------------------------
// Clock / speech / audio
// ---------------------------------------------------------------------------

/// Request to render text on the LED clock matrix.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClockRequest {
    pub text: String,
    /// Append a degree symbol after the text (used for temperatures).
    pub show_degree: bool,
    pub priority: Priority,
    /// Time-to-live in seconds.
    pub ttl_secs: u64,
}

/// Request to speak text, play an audio URL, or play a chime.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpeakRequest {
    /// Text to synthesize and speak. Mutually exclusive with `audio_url`.
    #[serde(default)]
    pub text: Option<String>,
    /// URL of a pre-rendered audio file to play. Mutually exclusive with `text`.
    #[serde(default)]
    pub audio_url: Option<String>,
    /// Play a short confirmation chime before/after the utterance.
    #[serde(default)]
    pub chime: bool,
    pub priority: Priority,
}

/// Where audio output is routed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AudioOutputMode {
    #[serde(rename = "speaker")]
    Speaker,
    #[serde(rename = "bluetooth_headphones")]
    BluetoothHeadphones,
}

// ---------------------------------------------------------------------------
// Commands and events
// ---------------------------------------------------------------------------

/// A command sent from the controller to the device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DeviceCommand {
    Led(LedRequest),
    Clock(ClockRequest),
    Speak(SpeakRequest),
    Nightlight {
        enable: bool,
        duration_secs: u64,
    },
    Sunrise {
        duration_secs: u64,
    },
    SetAudioOutput(AudioOutputMode),
    /// Release whatever effect currently owns the given priority.
    ClearPriority(Priority),
}

/// An event reported by the device back to the controller.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DeviceEvent {
    HandWave,
    HandHold {
        duration_ms: u64,
    },
    MuteToggled {
        muted: bool,
    },
    /// The device accepted a command at the given priority.
    Ack {
        priority: Priority,
    },
    Heartbeat {
        uptime_secs: u64,
    },
}

// ---------------------------------------------------------------------------
// Device profile
// ---------------------------------------------------------------------------

/// Feature flags describing what a given device model actually has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capabilities {
    pub has_proximity: bool,
    pub has_ring_fb: bool,
    pub has_logo_fb: bool,
    pub has_clock: bool,
    pub has_bt_source: bool,
    pub has_pd: bool,
}

impl Capabilities {
    /// All-false capabilities, useful as a starting point.
    pub const fn none() -> Self {
        Self {
            has_proximity: false,
            has_ring_fb: false,
            has_logo_fb: false,
            has_clock: false,
            has_bt_source: false,
            has_pd: false,
        }
    }
}

/// Hardware description of a station model, deserialized from the TOML
/// profiles shipped in the workspace `profiles/` directory.
///
/// Paths are sysfs/device-tree locations on the device itself; anything a
/// model may lack is an `Option`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceProfile {
    /// Internal model codename (e.g. `cucumber`, `plum`).
    pub model: String,

    // --- LED geometry -----------------------------------------------------
    pub ring_leds: u32,
    pub logo_leds: u32,

    // --- Framebuffers -------------------------------------------------------
    #[serde(default)]
    pub ring_fb: Option<String>,
    #[serde(default)]
    pub logo_fb: Option<String>,

    // --- LED sysfs name prefixes -------------------------------------------
    pub ring_led_prefix: String,
    pub logo_led_prefix: String,
    pub clock_led_prefix: String,

    // --- Sensors / sysfs ----------------------------------------------------
    #[serde(default)]
    pub light_sensor_name: Option<String>,
    #[serde(default)]
    pub proximity_diff_path: Option<String>,
    /// Calibrated "hand near" diff value (overrides the built-in 900).
    #[serde(default)]
    pub proximity_near_threshold: Option<i32>,
    /// Calibrated "hand far" diff value (overrides the built-in 700).
    #[serde(default)]
    pub proximity_far_threshold: Option<i32>,
    #[serde(default)]
    pub thermal_zone: Option<String>,
    #[serde(default)]
    pub pd_supply_path: Option<String>,

    // --- Connectivity -------------------------------------------------------
    #[serde(default)]
    pub bt_headphones_mac: Option<String>,

    pub capabilities: Capabilities,
}

impl DeviceProfile {
    /// Parse a profile from TOML text.
    pub fn from_toml(s: &str) -> Result<DeviceProfile, toml::de::Error> {
        toml::from_str(s)
    }

    /// Number of individually addressable LEDs across ring + logo.
    pub fn total_leds(&self) -> u32 {
        self.ring_leds + self.logo_leds
    }

    /// Sysfs path of LED number `idx` for the given target, e.g.
    /// `cucumber:white:ring-3`.
    pub fn led_sysfs_name(&self, target: LedTarget, idx: u32) -> Option<String> {
        let (prefix, count) = match target {
            LedTarget::Ring => (&self.ring_led_prefix, self.ring_leds),
            LedTarget::Logo => (&self.logo_led_prefix, self.logo_leds),
        };
        if idx >= count {
            return None;
        }
        Some(format!("{prefix}{idx}"))
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn priority_numeric_values() {
        assert_eq!(Priority::Clock.as_u16(), 10);
        assert_eq!(Priority::Nightlight.as_u16(), 20);
        assert_eq!(Priority::Weather.as_u16(), 30);
        assert_eq!(Priority::Pager.as_u16(), 40);
        assert_eq!(Priority::Reminder.as_u16(), 50);
        assert_eq!(Priority::Alarm.as_u16(), 60);
        assert_eq!(Priority::Emergency.as_u16(), 100);
    }

    #[test]
    fn priority_ordering() {
        assert!(Priority::Emergency > Priority::Alarm);
        assert!(Priority::Alarm > Priority::Reminder);
        assert!(Priority::Reminder > Priority::Pager);
        assert!(Priority::Pager > Priority::Weather);
        assert!(Priority::Weather > Priority::Nightlight);
        assert!(Priority::Nightlight > Priority::Clock);
        assert!(Priority::Clock < Priority::Emergency);

        // Ord matches the numeric ordering.
        let all = [
            Priority::Clock,
            Priority::Nightlight,
            Priority::Weather,
            Priority::Pager,
            Priority::Reminder,
            Priority::Alarm,
            Priority::Emergency,
        ];
        for w in all.windows(2) {
            assert!(w[0] < w[1]);
            assert!(w[0].as_u16() < w[1].as_u16());
        }
    }

    #[test]
    fn priority_roundtrip_from_u16() {
        for p in [
            Priority::Clock,
            Priority::Nightlight,
            Priority::Weather,
            Priority::Pager,
            Priority::Reminder,
            Priority::Alarm,
            Priority::Emergency,
        ] {
            assert_eq!(Priority::from_u16(p.as_u16()), Some(p));
        }
        assert_eq!(Priority::from_u16(77), None);
    }

    #[test]
    fn rgb_hex_roundtrip() {
        let c = Rgb::new(0xff, 0x88, 0x00);
        assert_eq!(c.to_hex(), "ff8800");
        assert_eq!(Rgb::from_hex("ff8800"), Some(c));
        assert_eq!(Rgb::from_hex("#FF8800"), Some(c));
        assert_eq!(Rgb::from_hex("f80"), Some(c));
        assert_eq!(Rgb::from_hex("xyz"), None);
    }

    #[test]
    fn led_request_json_roundtrip() {
        let req = LedRequest {
            target: LedTarget::Ring,
            color: Rgb::new(255, 128, 0),
            priority: Priority::Alarm,
            ttl_secs: 30,
            pulse: true,
        };
        let json = serde_json::to_string(&req).unwrap();
        let back: LedRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(back, req);
        assert!(json.contains("\"ring\""));
    }

    #[test]
    fn command_json_roundtrip() {
        let cmds = vec![
            DeviceCommand::Led(LedRequest {
                target: LedTarget::Logo,
                color: Rgb::new(1, 2, 3),
                priority: Priority::Pager,
                ttl_secs: 5,
                pulse: false,
            }),
            DeviceCommand::Clock(ClockRequest {
                text: "21°".into(),

                show_degree: true,
                priority: Priority::Clock,
                ttl_secs: 0,
            }),
            DeviceCommand::Speak(SpeakRequest {
                text: Some("timer set".into()),
                audio_url: None,
                chime: true,
                priority: Priority::Reminder,
            }),
            DeviceCommand::Speak(SpeakRequest {
                text: None,
                audio_url: Some("https://example.invalid/chime.wav".into()),
                chime: false,
                priority: Priority::Weather,
            }),
            DeviceCommand::Nightlight {
                enable: true,
                duration_secs: 600,
            },
            DeviceCommand::Sunrise {
                duration_secs: 1800,
            },
            DeviceCommand::SetAudioOutput(AudioOutputMode::BluetoothHeadphones),
            DeviceCommand::ClearPriority(Priority::Nightlight),
        ];
        for cmd in cmds {
            let json = serde_json::to_string(&cmd).unwrap();
            let back: DeviceCommand = serde_json::from_str(&json).unwrap();
            assert_eq!(back, cmd, "round-trip failed for {json}");
        }
    }

    #[test]
    fn event_json_roundtrip() {
        let events = vec![
            DeviceEvent::HandWave,
            DeviceEvent::HandHold { duration_ms: 1200 },
            DeviceEvent::MuteToggled { muted: true },
            DeviceEvent::Ack {
                priority: Priority::Alarm,
            },
            DeviceEvent::Heartbeat {
                uptime_secs: 86_400,
            },
        ];
        for ev in events {
            let json = serde_json::to_string(&ev).unwrap();
            let back: DeviceEvent = serde_json::from_str(&json).unwrap();
            assert_eq!(back, ev, "round-trip failed for {json}");
        }
    }

    #[test]
    fn profile_toml_roundtrip_cucumber() {
        let toml_text = r#"
model = "cucumber"
ring_leds = 24
logo_leds = 6
ring_fb = "/dev/fb0"
logo_fb = "/dev/fb1"
ring_led_prefix = "cucumber:white:ring-"
logo_led_prefix = "cucumber:white:logo-"
clock_led_prefix = "cucumber:white:clock-"
light_sensor_name = "ltr308als01"
proximity_diff_path = "/sys/bus/i2c/devices/1-0012/diff"
thermal_zone = "/sys/class/thermal/thermal_zone0/temp"
pd_supply_path = "/sys/class/power_supply/ya_pd"

[capabilities]
has_proximity = true
has_ring_fb = true
has_logo_fb = true
has_clock = true
has_bt_source = true
has_pd = true
"#;
        let p = DeviceProfile::from_toml(toml_text).unwrap();
        assert_eq!(p.model, "cucumber");
        assert_eq!(p.total_leds(), 30);
        assert_eq!(
            p.led_sysfs_name(LedTarget::Ring, 3),
            Some("cucumber:white:ring-3".into())
        );
        assert_eq!(p.led_sysfs_name(LedTarget::Logo, 6), None);
        assert!(p.capabilities.has_bt_source);
    }

    #[test]
    fn profile_toml_roundtrip_plum() {
        let toml_text = r#"
model = "plum"
ring_leds = 12
logo_leds = 0
ring_fb = "/dev/fb0"
ring_led_prefix = "plum:white:ring-"
logo_led_prefix = "plum:white:logo-"
clock_led_prefix = "plum:white:clock-"
thermal_zone = "/sys/class/thermal/thermal_zone0/temp"

[capabilities]
has_proximity = false
has_ring_fb = true
has_logo_fb = false
has_clock = true
has_bt_source = false
has_pd = false
"#;
        let p = DeviceProfile::from_toml(toml_text).unwrap();
        assert!(!p.capabilities.has_proximity);
        assert!(!p.capabilities.has_pd);
        assert_eq!(p.led_sysfs_name(LedTarget::Logo, 0), None);
    }

    #[test]
    fn profile_toml_proximity_thresholds() {
        let omitted = r#"
model = "cucumber"
ring_leds = 24
logo_leds = 6
ring_fb = "/dev/fb0"
logo_fb = "/dev/fb1"
ring_led_prefix = "cucumber:white:ring-"
logo_led_prefix = "cucumber:white:logo-"
clock_led_prefix = "cucumber:white:clock-"
light_sensor_name = "ltr308als01"
proximity_diff_path = "/sys/bus/i2c/devices/1-0012/diff"
thermal_zone = "/sys/class/thermal/thermal_zone0/temp"
pd_supply_path = "/sys/class/power_supply/ya_pd"

[capabilities]
has_proximity = false
has_ring_fb = true
has_logo_fb = true
has_clock = true
has_bt_source = true
has_pd = true
"#;
        let p = DeviceProfile::from_toml(omitted).unwrap();
        assert_eq!(p.proximity_near_threshold, None);
        assert_eq!(p.proximity_far_threshold, None);

        let configured = r#"
model = "cucumber"
ring_leds = 24
logo_leds = 6
ring_fb = "/dev/fb0"
logo_fb = "/dev/fb1"
ring_led_prefix = "cucumber:white:ring-"
logo_led_prefix = "cucumber:white:logo-"
clock_led_prefix = "cucumber:white:clock-"
light_sensor_name = "ltr308als01"
proximity_diff_path = "/sys/bus/i2c/devices/1-0012/diff"
proximity_near_threshold = 18000
proximity_far_threshold = 10000
thermal_zone = "/sys/class/thermal/thermal_zone0/temp"
pd_supply_path = "/sys/class/power_supply/ya_pd"
bt_headphones_mac = "AA:BB:CC:DD:EE:FF"

[capabilities]
has_proximity = true
has_ring_fb = true
has_logo_fb = true
has_clock = true
has_bt_source = true
has_pd = true
"#;
        let p = DeviceProfile::from_toml(configured).unwrap();
        assert_eq!(p.proximity_near_threshold, Some(18000));
        assert_eq!(p.proximity_far_threshold, Some(10000));
        let written = toml::to_string(&p).unwrap();
        let reparsed = DeviceProfile::from_toml(&written).unwrap();
        assert_eq!(reparsed, p);
    }
}
