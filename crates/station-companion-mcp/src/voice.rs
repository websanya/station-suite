#![forbid(unsafe_code)]
//! Голосовые команды колонки. Проверка Bearer выполняется в main.rs.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::Duration;

use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use station_protocol::{
    AudioOutputMode, ClockRequest, DeviceCommand, LedRequest, LedTarget, Priority, Rgb,
};

use crate::config::{CompanionConfig, StationProfile};
use crate::store::Store;
use crate::weather::{format_weather_payload, resolve_default_weather_report};

#[derive(Debug, Deserialize)]
pub struct VoiceRequest {
    pub text: String,
    #[serde(default)]
    // Поля из webhook JSON-контракта quasar-bridge: в коде не читаются.
    #[allow(dead_code)]
    pub speaker: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    pub active: bool,
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct VoiceAudio {
    pub url: String,
    pub live: bool,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct VoiceResponse {
    pub handled: bool,
    pub active: bool,
    pub speech: String,
    pub speak: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio: Option<VoiceAudio>,
    pub stop: bool,
    pub suppress_listening: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VoiceCommand {
    NightlightOn {
        duration_secs: u64,
    },
    NightlightOff,
    RingColor {
        r: u8,
        g: u8,
        b: u8,
        duration_secs: u64,
    },
    RingOff,
    SunriseStart {
        duration_secs: u64,
    },
    SunriseStop,
    WeatherOnClock,
    AudioOutput(AudioOutputMode),
    ReminderAck,
    InternetRadio {
        query: String,
    },
}

pub fn normalize_voice_text(text: &str) -> String {
    let lower = text.trim().to_lowercase().replace('ё', "е");
    let joined = lower.split_whitespace().collect::<Vec<_>>().join(" ");
    let edge = |c: char| !c.is_alphanumeric();
    let mut s = joined.trim_matches(edge);
    'strip: loop {
        for word in ["алиса", "яндекс", "пожалуйста", "будь добра"] {
            if let Some(rest) = s.strip_prefix(word) {
                if !rest.starts_with(char::is_alphanumeric) {
                    s = rest.trim_start_matches(edge);
                    continue 'strip;
                }
            }
        }
        return s.to_string();
    }
}

/// Отделяет хвост "на N минут/часов" и возвращает основу фразы и секунды.
fn split_duration(s: &str) -> (String, Option<u64>) {
    let w: Vec<&str> = s.split(' ').collect();
    let n = w.len();
    let unit = |u: &str| match u {
        "минуту" | "минуты" | "минут" => Some(60),
        "час" | "часа" | "часов" => Some(3600),
        _ => None,
    };
    if let Some(mult) = w.last().and_then(|u| unit(u)) {
        if n >= 3 && w[n - 3] == "на" {
            if let Ok(v) = w[n - 2].parse::<u64>() {
                return (w[..n - 3].join(" "), Some(v.saturating_mul(mult)));
            }
        }
        if n >= 2 && w[n - 2] == "на" {
            return (w[..n - 2].join(" "), Some(mult));
        }
    }
    (s.to_string(), None)
}

fn color_rgb(word: &str) -> Option<(u8, u8, u8)> {
    Some(match word {
        "теплую" | "теплое" => (255, 147, 41),
        "белую" | "белое" => (255, 255, 255),
        "синюю" | "синее" => (0, 0, 255),
        "голубую" | "голубое" => (0, 170, 255),
        "зеленую" | "зеленое" => (0, 255, 0),
        "красную" | "красное" => (255, 0, 0),
        "оранжевую" | "оранжевое" => (255, 100, 0),
        "фиолетовую" | "фиолетовое" => (150, 0, 255),
        _ => return None,
    })
}

fn radio_query(s: &str) -> Option<String> {
    // Жесткий гард: запросы к Apple Music сюда не попадают.
    if ["эпл", "эппл", "apple", "яблочн", "епл"]
        .iter()
        .any(|m| s.contains(m))
    {
        return None;
    }
    if let Some(tail) = s.strip_prefix("включи радио 101") {
        if tail.is_empty() {
            return Some("101.ru".into());
        }
        return tail.strip_prefix(' ').map(str::to_string);
    }
    [
        "включи интернет радио ",
        "включи интернет-радио ",
        "найди радио ",
        "найди радиостанцию ",
    ]
    .iter()
    .find_map(|p| s.strip_prefix(p))
    .map(str::to_string)
}

pub fn classify_voice_command(text: &str) -> Option<VoiceCommand> {
    use VoiceCommand as C;
    let s = normalize_voice_text(text);
    let (base, dur) = split_duration(&s);
    let secs = |default: u64| dur.unwrap_or(default).clamp(60, 10_800);
    let ring = |(r, g, b): (u8, u8, u8)| C::RingColor {
        r,
        g,
        b,
        duration_secs: secs(600),
    };
    let off = |v: &str| matches!(v, "выключи" | "погаси" | "отключи");
    let words: Vec<&str> = base.split(' ').collect();

    // Команды с необязательной длительностью.
    match words.as_slice() {
        ["включи", "ночник"]
        | ["включи", "теплый", "ночник"]
        | ["теплый", "ночник"]
        | ["ночник", "на", "колонке"]
        | ["включи", "ночник", "на", "колонке"] => {
            return Some(C::NightlightOn {
                duration_secs: secs(120),
            });
        }
        ["включи" | "запусти", "рассвет"] => {
            return Some(C::SunriseStart {
                duration_secs: secs(1800),
            });
        }
        ["включи", color, "подсветку"] => return color_rgb(color).map(ring),
        ["зажги", "кольцо"] => return Some(ring((255, 147, 41))),
        ["зажги", "кольцо", color] | ["зажги", color, "кольцо"] => {
            return color_rgb(color).map(ring);
        }
        _ => {}
    }

    // Остальные команды длительность не принимают.
    if dur.is_none() {
        match words.as_slice() {
            [v, "ночник"] if off(v) => return Some(C::NightlightOff),
            [v, "подсветку" | "кольцо"] if off(v) => return Some(C::RingOff),
            ["выключи" | "останови" | "отключи", "рассвет"] => {
                return Some(C::SunriseStop)
            }
            _ => {}
        }
        let weather = base.strip_prefix("покажи ").unwrap_or(&base);
        if matches!(
            weather,
            "погода на часах" | "погоду на часах" | "температура на часах" | "температуру на часах"
        ) {
            return Some(C::WeatherOnClock);
        }
        match base.as_str() {
            "переключи на наушники" | "переключи звук на наушники" | "включи наушники" =>
            {
                return Some(C::AudioOutput(AudioOutputMode::BluetoothHeadphones));
            }
            "верни звук на колонку" | "переключи на колонку" | "переключи звук на колонку" =>
            {
                return Some(C::AudioOutput(AudioOutputMode::Speaker));
            }
            _ => {}
        }
        if let [verb, middle @ .., last] = words.as_slice() {
            if matches!(*verb, "закрой" | "подтверди" | "погаси" | "отметь")
                && matches!(*last, "напоминание" | "напоминания")
                && middle.iter().all(|w| matches!(*w, "это" | "все"))
            {
                return Some(C::ReminderAck);
            }
        }
    }
    radio_query(&s).map(|query| C::InternetRadio { query })
}

fn public_v4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    !(ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_documentation()
        || ip.is_unspecified()
        || ip.is_multicast()
        || (o[0] == 100 && (64..=127).contains(&o[1]))
        || o[0] == 0
        || o[0] >= 240)
}

fn public_v6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return public_v4(v4);
    }
    let first = ip.segments()[0];
    !(ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || (first & 0xfe00) == 0xfc00
        || (first & 0xffc0) == 0xfe80)
}

pub fn is_safe_public_stream_url(raw: &str) -> bool {
    if raw.chars().any(char::is_control) {
        return false;
    }
    let Ok(url) = Url::parse(raw) else {
        return false;
    };
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return false;
    }
    let host = url.host_str().unwrap_or_default();
    let host = host
        .trim_matches(|c| c == '[' || c == ']')
        .trim_end_matches('.');
    if host.is_empty()
        || host == "localhost"
        || [".localhost", ".local", ".internal"]
            .iter()
            .any(|s| host.ends_with(s))
    {
        return false;
    }
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => public_v4(ip),
        Ok(IpAddr::V6(ip)) => public_v6(ip),
        Err(_) => true,
    }
}

fn say(speech: impl Into<String>) -> VoiceResponse {
    VoiceResponse {
        handled: true,
        speech: speech.into(),
        speak: true,
        suppress_listening: true,
        ..Default::default()
    }
}

/// Команды station-hw и фраза ответа.
fn to_device(cmd: &VoiceCommand) -> (Vec<Value>, &'static str) {
    use VoiceCommand as C;
    let enc = |c: DeviceCommand| serde_json::to_value(c).expect("DeviceCommand serializes");
    let led = |r: u8, g: u8, b: u8, priority: Priority, ttl_secs: u64| {
        enc(DeviceCommand::Led(LedRequest {
            target: LedTarget::Ring,
            color: Rgb::new(r, g, b),
            priority,
            ttl_secs,
            pulse: false,
        }))
    };
    let clear = |p: Priority| enc(DeviceCommand::ClearPriority(p));
    match cmd {
        C::NightlightOn { duration_secs } => (
            vec![enc(DeviceCommand::Nightlight {
                enable: true,
                duration_secs: *duration_secs,
            })],
            "Включаю ночник.",
        ),
        C::NightlightOff => (
            vec![enc(DeviceCommand::Nightlight {
                enable: false,
                duration_secs: 0,
            })],
            "Ночник выключен.",
        ),
        C::RingColor {
            r,
            g,
            b,
            duration_secs,
        } => (
            vec![led(*r, *g, *b, Priority::Nightlight, *duration_secs)],
            "Включаю подсветку.",
        ),
        C::RingOff => (
            [Priority::Nightlight, Priority::Pager, Priority::Reminder]
                .map(clear)
                .to_vec(),
            "Подсветка выключена.",
        ),
        C::SunriseStart { duration_secs } => (
            vec![enc(DeviceCommand::Sunrise {
                duration_secs: *duration_secs,
            })],
            "Запускаю рассвет.",
        ),
        C::SunriseStop => (vec![clear(Priority::Alarm)], "Рассвет остановлен."),
        C::AudioOutput(mode) => (
            vec![enc(DeviceCommand::SetAudioOutput(*mode))],
            "Переключаю звук.",
        ),
        C::WeatherOnClock | C::ReminderAck | C::InternetRadio { .. } => (Vec::new(), ""),
    }
}

/// Отправляет запрос на все цели; ошибка, если целей нет или хоть одна не ответила.
async fn post_all(
    client: &reqwest::Client,
    cfg: &CompanionConfig,
    targets: &[String],
    path: &str,
    body: Option<&Value>,
) -> Result<(), String> {
    if targets.is_empty() {
        return Err("нет целей station-hw".into());
    }
    let token = cfg.station_hw_token();
    let mut result = Ok(());
    for base in targets {
        let mut rq = client
            .post(format!("{}{path}", base.trim_end_matches('/')))
            .timeout(Duration::from_secs(5));
        if let Some(t) = &token {
            rq = rq.bearer_auth(t);
        }
        if let Some(b) = body {
            rq = rq.json(b);
        }
        if let Err(e) = rq.send().await.and_then(|r| r.error_for_status()) {
            result = Err(e.without_url().to_string());
        }
    }
    result
}

async fn run_hw(
    client: &reqwest::Client,
    cfg: &CompanionConfig,
    targets: &[String],
    cmd: &VoiceCommand,
) -> VoiceResponse {
    let (mut bodies, mut speech) = to_device(cmd);
    if *cmd == VoiceCommand::WeatherOnClock {
        let Ok(report) = resolve_default_weather_report(client, cfg).await else {
            return say("Не удалось получить погоду.");
        };
        let payload = format_weather_payload(
            report.temp_c,
            report.apparent_c,
            report.european_aqi,
            cfg.weather_aqi_threshold.unwrap_or(60),
        );
        bodies = vec![serde_json::to_value(DeviceCommand::Clock(ClockRequest {
            text: payload,
            show_degree: true,
            priority: Priority::Weather,
            ttl_secs: 1800,
        }))
        .expect("ClockRequest serializes")];
        speech = "Показываю погоду на часах.";
    }
    for body in &bodies {
        if post_all(client, cfg, targets, "/v1/command", Some(body))
            .await
            .is_err()
        {
            return say("Не получилось связаться с колонкой.");
        }
    }
    say(speech)
}

fn pct_encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' => char::from(b).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[derive(Deserialize)]
struct RadioStation {
    #[serde(default)]
    name: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    url_resolved: String,
}

async fn find_radio(client: &reqwest::Client, query: &str) -> Result<VoiceResponse, String> {
    let endpoint = format!(
        "https://de1.api.radio-browser.info/json/stations/byname/{}",
        pct_encode(query)
    );
    let stations: Vec<RadioStation> = client
        .get(endpoint)
        .timeout(Duration::from_secs(6))
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| e.without_url().to_string())?
        .json()
        .await
        .map_err(|e| e.without_url().to_string())?;
    let (name, url) = stations
        .into_iter()
        .find_map(|s| {
            let url = [s.url_resolved, s.url]
                .into_iter()
                .find(|u| is_safe_public_stream_url(u))?;
            Some((s.name.trim().to_string(), url))
        })
        .ok_or("станция не найдена")?;
    Ok(VoiceResponse {
        audio: Some(VoiceAudio {
            url,
            live: true,
            title: name.clone(),
            stream_id: None,
        }),
        ..say(format!("Включаю радио {name}."))
    })
}

pub async fn handle_voice(
    client: &reqwest::Client,
    cfg: &CompanionConfig,
    store: &Store,
    caller_station: Option<&str>,
    req: VoiceRequest,
) -> VoiceResponse {
    let Some(cmd) = classify_voice_command(&req.text) else {
        return VoiceResponse::default();
    };
    if req.dry_run {
        return VoiceResponse {
            handled: true,
            ..Default::default()
        };
    }
    let caller = caller_station.map(str::trim).filter(|s| !s.is_empty());
    let profile = match caller {
        Some(a) => store
            .get_station_profile(a, cfg.default_station_profile)
            .unwrap_or(cfg.default_station_profile),
        None => cfg.default_station_profile,
    };
    let is_child = profile == StationProfile::Child;
    if is_child && caller.is_none() {
        return say("Не могу определить колонку, команда не выполнена.");
    }
    if let VoiceCommand::InternetRadio { query } = &cmd {
        return find_radio(client, query)
            .await
            .unwrap_or_else(|_| say("Не нашла подходящую радиостанцию."));
    }
    let targets = cfg.resolve_station_hw_targets(caller);
    if cmd == VoiceCommand::ReminderAck {
        if store.ack_all_fired_for_station(caller, is_child).is_err() {
            return say("Не удалось закрыть напоминания.");
        }
        // Отметка в хранилище уже сделана, сигнал на колонке гасим по возможности.
        let ack_targets = if is_child {
            targets.unwrap_or_default()
        } else if cfg.station_hw_urls.is_empty() {
            cfg.broadcast_station_hw_targets()
        } else {
            let mut list = Vec::new();
            for (alias, url) in &cfg.station_hw_urls {
                let norm = alias.trim().to_lowercase();
                if matches!(
                    store.get_station_profile(&norm, cfg.default_station_profile),
                    Ok(StationProfile::Adult)
                ) {
                    let trimmed = url.trim_end_matches('/').to_string();
                    if !trimmed.is_empty() && !list.contains(&trimmed) {
                        list.push(trimmed);
                    }
                }
            }
            if let Ok(extra) = targets {
                for url in extra {
                    let trimmed = url.trim_end_matches('/').to_string();
                    if !trimmed.is_empty() && !list.contains(&trimmed) {
                        list.push(trimmed);
                    }
                }
            }
            list
        };
        let cleared = post_all(client, cfg, &ack_targets, "/v1/ack", None)
            .await
            .is_ok();
        return say(if cleared {
            "Напоминания закрыты."
        } else {
            "Напоминания отмечены, но колонка не ответила."
        });
    }
    match targets {
        Ok(t) => run_hw(client, cfg, &t, &cmd).await,
        Err(_) => say("Колонка не настроена."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use VoiceCommand as C;

    fn check(text: &str, want: C) {
        assert_eq!(classify_voice_command(text), Some(want), "{text}");
    }

    #[test]
    fn all_commands_and_durations() {
        check(
            "Алиса, включи ночник!",
            C::NightlightOn { duration_secs: 120 },
        );
        check(
            "включи ночник на 5 минут",
            C::NightlightOn { duration_secs: 300 },
        );
        check(
            "включи ночник на 9 часов",
            C::NightlightOn {
                duration_secs: 10_800,
            },
        );
        check("выключи ночник", C::NightlightOff);
        check(
            "включи синюю подсветку на час",
            C::RingColor {
                r: 0,
                g: 0,
                b: 255,
                duration_secs: 3600,
            },
        );
        check("погаси кольцо", C::RingOff);
        check(
            "запусти рассвет",
            C::SunriseStart {
                duration_secs: 1800,
            },
        );
        check("останови рассвет", C::SunriseStop);
        check("покажи погоду на часах", C::WeatherOnClock);
        check(
            "включи наушники",
            C::AudioOutput(AudioOutputMode::BluetoothHeadphones),
        );
        check(
            "верни звук на колонку",
            C::AudioOutput(AudioOutputMode::Speaker),
        );
        check("закрой все напоминания", C::ReminderAck);
        check(
            "включи радио 101",
            C::InternetRadio {
                query: "101.ru".into(),
            },
        );
        check(
            "найди радио джаз",
            C::InternetRadio {
                query: "джаз".into(),
            },
        );
        assert_eq!(
            normalize_voice_text("Пожалуйста, т\u{451}плый ночник."),
            "теплый ночник"
        );
    }

    #[test]
    fn negatives_and_apple_guard() {
        for t in [
            "включи радио 101 apple",
            "найди радио эпл мьюзик",
            "включи интернет радио яблочное",
            "расскажи новости",
            "напомни купить хлеб",
            "включи музыку",
            "передай на кухню ужин готов",
        ] {
            assert_eq!(classify_voice_command(t), None, "{t}");
        }
    }

    #[test]
    fn ssrf() {
        for u in [
            "http://127.0.0.1/",
            "http://10.0.0.1/",
            "http://172.16.0.1/",
            "http://192.168.1.1/",
            "http://100.64.0.1/",
            "http://[::1]/",
            "http://[::ffff:127.0.0.1]/",
            "http://localhost/",
            "http://foo.local/",
            "http://u:p@example.com/",
            "file:///etc/passwd",
        ] {
            assert!(!is_safe_public_stream_url(u), "{u}");
        }
        assert!(is_safe_public_stream_url("https://example.com/live.mp3"));
    }

    #[test]
    fn commands_match_protocol() {
        for t in [
            "включи ночник",
            "выключи ночник",
            "зажги кольцо",
            "выключи подсветку",
            "включи рассвет",
            "выключи рассвет",
            "включи наушники",
        ] {
            let cmd = classify_voice_command(t).expect(t);
            for body in to_device(&cmd).0 {
                serde_json::from_value::<DeviceCommand>(body).expect(t);
            }
        }
    }

    async fn run(profile: StationProfile, text: &str, dry_run: bool) -> VoiceResponse {
        let mut cfg = CompanionConfig::from_toml("").expect("default config");
        cfg.default_station_profile = profile;
        let store = Store::open_in_memory().expect("store");
        let req = VoiceRequest {
            text: text.into(),
            speaker: None,
            active: false,
            dry_run,
        };
        handle_voice(&reqwest::Client::new(), &cfg, &store, None, req).await
    }

    #[tokio::test]
    async fn dry_run_and_reminder_profiles() {
        let dry = run(StationProfile::Adult, "найди радио джаз", true).await;
        assert!(dry.handled && dry.audio.is_none() && dry.speech.is_empty());
        assert!(!run(StationProfile::Adult, "новости", true).await.handled);
        let child = run(StationProfile::Child, "закрой напоминание", false).await;
        assert!(child.speech.contains("Не могу определить"));
        let adult = run(StationProfile::Adult, "закрой напоминание", false).await;
        assert!(adult.speech.starts_with("Напоминания"));
    }
}
