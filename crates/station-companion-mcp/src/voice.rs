#![forbid(unsafe_code)]
//! Голосовые команды колонки. Проверка Bearer выполняется в main.rs.
//!
//! Допущение о radio.rs: pick_live_url, fetch_icy_title и search_radio_browser
//! объявлены как async fn.

use std::net::IpAddr;
use std::time::Duration;

use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use station_protocol::{
    AudioOutputMode, ClockRequest, DeviceCommand, LedRequest, LedTarget, Priority, Rgb,
};

use crate::config::{CompanionConfig, StationProfile};
use crate::radio::{self, RadioCatalog, RadioCatalogHandle, RadioStation};
use crate::store::{RadioSessionRow, Store};
use crate::weather::{format_weather_payload, resolve_default_weather_report};

#[derive(Debug, Deserialize)]
pub struct VoiceRequest {
    pub text: String,
    #[serde(default)]
    // Поле из webhook JSON-контракта quasar-bridge: в коде не читается.
    #[allow(dead_code)]
    pub speaker: Option<String>,
    #[serde(default)]
    pub active: bool,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default)]
    pub lang: Option<String>,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    Ru,
    En,
}

pub fn detect_lang(text: &str, explicit: Option<&str>, default: Option<&str>) -> Lang {
    if let Some(l) = explicit.map(|l| l.trim().to_lowercase()) {
        if l.starts_with("ru") {
            return Lang::Ru;
        }
        if l.starts_with("en") {
            return Lang::En;
        }
    }
    if text.chars().any(|c| ('\u{0400}'..='\u{04FF}').contains(&c)) {
        Lang::Ru
    } else if text.chars().any(|c| c.is_ascii_alphabetic()) {
        Lang::En
    } else if default.is_some_and(|d| d.trim().eq_ignore_ascii_case("ru")) {
        Lang::Ru
    } else {
        Lang::En
    }
}

fn say(lang: Lang, active: bool, ru: impl Into<String>, en: impl Into<String>) -> VoiceResponse {
    VoiceResponse {
        handled: true,
        active,
        speech: match lang {
            Lang::Ru => ru.into(),
            Lang::En => en.into(),
        },
        speak: true,
        audio: None,
        stop: false,
        suppress_listening: true,
    }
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
}

pub fn normalize_voice_text(text: &str) -> String {
    const LEADING: [&str; 10] = [
        "hey alice",
        "hey, alice",
        "алиса",
        "яндекс",
        "alice",
        "station",
        "computer",
        "пожалуйста",
        "будь добра",
        "please",
    ];
    const TRAILING: [&str; 3] = ["пожалуйста", "будь добра", "please"];

    let lower = text.to_lowercase().replace('\u{0451}', "\u{0435}");
    let joined = lower.split_whitespace().collect::<Vec<_>>().join(" ");
    let edge = |c: char| !c.is_alphanumeric();
    let mut s = joined.trim_matches(edge);
    loop {
        let before = s;
        for word in LEADING {
            if let Some(rest) = s.strip_prefix(word) {
                if !rest.starts_with(char::is_alphanumeric) {
                    s = rest.trim_matches(edge);
                }
            }
        }
        for word in TRAILING {
            if let Some(rest) = s.strip_suffix(word) {
                if !rest.ends_with(char::is_alphanumeric) {
                    s = rest.trim_matches(edge);
                }
            }
        }
        if s == before {
            return s.to_string();
        }
    }
}

/// Отделяет хвост с длительностью и возвращает основу фразы и секунды.
fn split_duration(s: &str) -> (String, Option<u64>) {
    let w: Vec<&str> = s.split(' ').collect();
    let n = w.len();
    let (prep, mult) = match w.last().copied().unwrap_or_default() {
        "минуту" | "минуты" | "минут" => ("на", 60),
        "час" | "часа" | "часов" => ("на", 3600),
        "minute" | "minutes" => ("for", 60),
        "hour" | "hours" => ("for", 3600),
        _ => return (s.to_string(), None),
    };
    if n >= 3 && w[n - 3] == prep {
        let amount = match w[n - 2] {
            "a" | "an" if prep == "for" => Some(1),
            other => other.parse::<u64>().ok(),
        };
        if let Some(v) = amount {
            return (w[..n - 3].join(" "), Some(v.saturating_mul(mult)));
        }
    }
    if n >= 2 && prep == "на" && w[n - 2] == prep {
        return (w[..n - 2].join(" "), Some(mult));
    }
    (s.to_string(), None)
}

/// Фраза без длительности и вежливых слов плюс длительность.
fn base_phrase(text: &str) -> (String, Option<u64>) {
    let (base, dur) = split_duration(&normalize_voice_text(text));
    (normalize_voice_text(&base), dur)
}

fn color_rgb(word: &str) -> Option<(u8, u8, u8)> {
    Some(match word {
        "теплую" | "теплое" | "warm" => (255, 147, 41),
        "белую" | "белое" | "white" => (255, 255, 255),
        "синюю" | "синее" | "blue" => (0, 0, 255),
        "голубую" | "голубое" | "cyan" => (0, 170, 255),
        "зеленую" | "зеленое" | "green" => (0, 255, 0),
        "красную" | "красное" | "red" => (255, 0, 0),
        "оранжевую" | "оранжевое" | "orange" => (255, 100, 0),
        "фиолетовую" | "фиолетовое" | "purple" => (150, 0, 255),
        _ => return None,
    })
}

pub fn classify_voice_command(text: &str) -> Option<VoiceCommand> {
    use VoiceCommand as C;
    let (base, dur) = base_phrase(text);
    let secs = |default: u64| dur.unwrap_or(default).clamp(60, 10_800);
    let ring = |(r, g, b): (u8, u8, u8)| C::RingColor {
        r,
        g,
        b,
        duration_secs: secs(600),
    };
    let on = |v: &str| matches!(v, "включи" | "включить");
    let off = |v: &str| {
        matches!(
            v,
            "выключи" | "выключить" | "погаси" | "погасить" | "отключи" | "отключить"
        )
    };
    let start = |v: &str| matches!(v, "включи" | "включить" | "запусти" | "запустить");
    let stop = |v: &str| {
        matches!(
            v,
            "выключи"
                | "выключить"
                | "останови"
                | "остановить"
                | "отключи"
                | "отключить"
        )
    };
    let light = |v: &str| matches!(v, "зажги" | "зажечь");
    let words: Vec<&str> = base.split(' ').collect();

    // Команды с необязательной длительностью.
    match words.as_slice() {
        [v, "ночник"] | [v, "теплый", "ночник"] | [v, "ночник", "на", "колонке"] if on(v) =>
        {
            return Some(C::NightlightOn {
                duration_secs: secs(120),
            });
        }
        ["теплый", "ночник"]
        | ["ночник", "на", "колонке"]
        | ["turn", "on", "nightlight"]
        | ["turn", "on", "the", "nightlight"]
        | ["nightlight", "on"] => {
            return Some(C::NightlightOn {
                duration_secs: secs(120),
            });
        }
        [v, "рассвет"] if start(v) => {
            return Some(C::SunriseStart {
                duration_secs: secs(1800),
            });
        }
        ["start", "sunrise"] | ["turn", "on", "sunrise"] => {
            return Some(C::SunriseStart {
                duration_secs: secs(1800),
            });
        }
        [v, color, "подсветку"] if on(v) => return color_rgb(color).map(ring),
        ["turn", "on", color, "light" | "ring"] => return color_rgb(color).map(ring),
        ["set", "ring", "to", color] => return color_rgb(color).map(ring),
        [v, "кольцо"] if light(v) => return Some(ring((255, 147, 41))),
        [v, "кольцо", color] | [v, color, "кольцо"] if light(v) => {
            return color_rgb(color).map(ring);
        }
        _ => {}
    }

    // Остальные команды длительность не принимают.
    if dur.is_some() {
        return None;
    }
    match words.as_slice() {
        [v, "ночник"] if off(v) => return Some(C::NightlightOff),
        ["turn", "off", "nightlight"]
        | ["turn", "off", "the", "nightlight"]
        | ["nightlight", "off"] => return Some(C::NightlightOff),
        [v, "подсветку" | "кольцо"] if off(v) => return Some(C::RingOff),
        ["turn", "off", "light" | "ring"] => return Some(C::RingOff),
        [v, "рассвет"] if stop(v) => return Some(C::SunriseStop),
        ["stop", "sunrise"] | ["turn", "off", "sunrise"] => return Some(C::SunriseStop),
        _ => {}
    }
    let weather = base
        .strip_prefix("покажи ")
        .or_else(|| base.strip_prefix("показать "))
        .unwrap_or(&base);
    if matches!(
        weather,
        "погода на часах"
            | "погоду на часах"
            | "температура на часах"
            | "температуру на часах"
            | "show weather on clock"
            | "weather on clock"
            | "weather on display"
            | "temperature on clock"
            | "show temperature on clock"
    ) {
        return Some(C::WeatherOnClock);
    }
    match base.as_str() {
        "переключи на наушники"
        | "переключить на наушники"
        | "переключи звук на наушники"
        | "переключить звук на наушники"
        | "включи наушники"
        | "включить наушники"
        | "switch to headphones"
        | "switch audio to headphones" => {
            return Some(C::AudioOutput(AudioOutputMode::BluetoothHeadphones));
        }
        "верни звук на колонку"
        | "вернуть звук на колонку"
        | "переключи на колонку"
        | "переключить на колонку"
        | "переключи звук на колонку"
        | "переключить звук на колонку"
        | "switch to speaker"
        | "switch audio to speaker" => {
            return Some(C::AudioOutput(AudioOutputMode::Speaker));
        }
        "acknowledge reminder"
        | "acknowledge reminders"
        | "dismiss reminder"
        | "dismiss reminders"
        | "close reminder"
        | "close reminders" => return Some(C::ReminderAck),
        _ => {}
    }
    if let [verb, middle @ .., last] = words.as_slice() {
        if matches!(
            *verb,
            "закрой"
                | "закрыть"
                | "подтверди"
                | "подтвердить"
                | "погаси"
                | "погасить"
                | "отметь"
                | "отметить"
        ) && matches!(*last, "напоминание" | "напоминания")
            && middle.iter().all(|w| matches!(*w, "это" | "все"))
        {
            return Some(C::ReminderAck);
        }
    }
    None
}

/// Жесткий гард по целым словам: запросы к Apple Music сюда не попадают.
fn is_apple_request(s: &str) -> bool {
    s.split(|c: char| !c.is_alphanumeric()).any(|w| {
        matches!(w, "apple" | "tonearm" | "эпл" | "эппл" | "епл" | "еппл")
            || w.starts_with("яблочн")
    })
}

fn has_radio_marker(t: &str) -> bool {
    ["радио", "radio", "fm", "эф эм"]
        .iter()
        .any(|m| t.contains(m))
        || t.split(' ').any(|w| w == "фм")
}

fn strip_radio_word(t: &str) -> Option<&str> {
    t.strip_prefix("радио ")
        .or_else(|| t.strip_prefix("radio "))
        .or_else(|| t.strip_suffix(" радио"))
        .or_else(|| t.strip_suffix(" radio"))
}

fn explicit_query(s: &str) -> Option<String> {
    let tail_101 = s
        .strip_prefix("включи радио 101")
        .or_else(|| s.strip_prefix("включить радио 101"));
    if let Some(tail) = tail_101 {
        if tail.is_empty() {
            return Some("101.ru".into());
        }
        if let Some(rest) = tail.strip_prefix(' ') {
            return Some(format!("101.ru {rest}"));
        }
    }
    [
        "включи интернет радио ",
        "включить интернет радио ",
        "включи интернет-радио ",
        "включить интернет-радио ",
        "найди радиостанцию ",
        "найти радиостанцию ",
        "найди радио ",
        "найти радио ",
        "play internet radio ",
        "find radio station ",
        "find radio ",
    ]
    .iter()
    .find_map(|p| s.strip_prefix(p))
    .map(str::to_string)
}

/// Шаг переключения и признак короткой фразы.
fn cycle_step(s: &str) -> Option<(i32, bool)> {
    Some(match s {
        "следующая станция"
        | "следующая радиостанция"
        | "следующая волна"
        | "next station"
        | "next radio station" => (1, false),
        "предыдущая станция"
        | "предыдущая радиостанция"
        | "предыдущая волна"
        | "previous station"
        | "previous radio station" => (-1, false),
        "дальше" | "следующая" | "next" => (1, true),
        "назад" | "предыдущая" | "previous" => (-1, true),
        _ => return None,
    })
}

#[derive(Debug, Clone)]
struct PlayTarget {
    station_id: String,
    name: String,
    group: String,
    urls: Vec<String>,
    trusted: bool,
    child_safe: bool,
    pre_probed: Option<String>,
}

#[derive(Debug, Clone)]
enum RadioAction {
    Play(PlayTarget),
    Search {
        query: String,
        enabled: bool,
    },
    Info {
        session: Option<RadioSessionRow>,
        icy: bool,
        trusted: bool,
    },
}

fn group_of(catalog: &RadioCatalog, id: &str, is_child: bool) -> String {
    catalog
        .groups(is_child)
        .into_iter()
        .find(|g| {
            catalog
                .find_group(g, is_child)
                .is_some_and(|(_, list)| list.iter().any(|s| s.id == id))
        })
        .unwrap_or_default()
}

fn target_of(
    catalog: &RadioCatalog,
    station: &RadioStation,
    group: Option<String>,
    is_child: bool,
) -> PlayTarget {
    PlayTarget {
        station_id: station.id.clone(),
        name: station.name.clone(),
        group: group
            .filter(|g| !g.is_empty())
            .unwrap_or_else(|| group_of(catalog, &station.id, is_child)),
        urls: station.urls.clone(),
        trusted: station.allow_lan,
        child_safe: station.child_safe,
        pre_probed: None,
    }
}

fn first_target(catalog: &RadioCatalog, is_child: bool) -> Option<PlayTarget> {
    catalog
        .first_allowed(is_child)
        .map(|s| target_of(catalog, s, None, is_child))
}

fn resume_target(
    catalog: &RadioCatalog,
    session: Option<RadioSessionRow>,
    is_child: bool,
) -> Option<PlayTarget> {
    if let Some(row) = session {
        if let Some(st) = catalog.by_id(&row.station_id, is_child) {
            return Some(target_of(catalog, st, Some(row.group_name), is_child));
        }
        // Внешняя станция вне каталога: только взрослым и только публичный адрес.
        if !is_child && is_safe_public_stream_url(&row.stream_url) {
            return Some(PlayTarget {
                station_id: row.station_id,
                name: row.station_name,
                group: row.group_name,
                urls: vec![row.stream_url],
                trusted: false,
                child_safe: row.child_safe,
                pre_probed: None,
            });
        }
    }
    first_target(catalog, is_child)
}

/// Единый разбор радиокоманд для dry_run и боевого выполнения.
fn resolve_radio_action(
    catalog: &RadioCatalog,
    store: &Store,
    cfg: &CompanionConfig,
    caller: Option<&str>,
    is_child: bool,
    active: bool,
    text: &str,
) -> Option<RadioAction> {
    if is_apple_request(&normalize_voice_text(text)) {
        return None;
    }
    let (base, _) = base_phrase(text);
    let session = || {
        store
            .get_radio_session(caller.unwrap_or_default())
            .ok()
            .flatten()
    };

    let asks_station = matches!(
        base.as_str(),
        "какая это станция"
            | "какое радио играет"
            | "what station is this"
            | "which radio station is playing"
    );
    let asks_song = active
        && matches!(
            base.as_str(),
            "что сейчас играет" | "что в эфире" | "what is playing" | "what song is playing"
        );
    if asks_station || asks_song {
        let row = session().filter(|r| {
            !is_child || (r.child_safe && catalog.by_id(&r.station_id, true).is_some())
        });
        let trusted = row.as_ref().is_some_and(|r| {
            catalog
                .by_id(&r.station_id, is_child)
                .is_some_and(|s| s.allow_lan && s.urls.contains(&r.stream_url))
        });
        return Some(RadioAction::Info {
            session: row,
            icy: asks_song,
            trusted,
        });
    }

    if let Some((step, short)) = cycle_step(&base) {
        if short && !active {
            return None;
        }
        let row = session();
        if short && row.is_none() {
            return None;
        }
        let next = row.and_then(|r| {
            catalog
                .next_in_scope(&r.station_id, &r.group_name, step, is_child)
                .map(|s| target_of(catalog, s, Some(r.group_name.clone()), is_child))
        });
        return next
            .or_else(|| first_target(catalog, is_child))
            .map(RadioAction::Play);
    }

    if let Some(query) = explicit_query(&base) {
        let local = catalog
            .find_station(&query, is_child)
            .or_else(|| catalog.find_station(&format!("радио {query}"), is_child));
        return Some(match local {
            Some(s) => RadioAction::Play(target_of(catalog, s, None, is_child)),
            None => RadioAction::Search {
                query,
                enabled: cfg.radio.search,
            },
        });
    }

    let rest = [
        "включи ",
        "включить ",
        "поставь ",
        "поставить ",
        "запусти ",
        "запустить ",
        "play ",
        "put on ",
    ]
    .iter()
    .find_map(|p| base.strip_prefix(p))?;
    if matches!(rest, "радио" | "последнее радио" | "radio" | "last radio") {
        return resume_target(catalog, session(), is_child).map(RadioAction::Play);
    }
    let bare = strip_radio_word(rest);
    if let Some(wanted) = bare {
        // An exact station name wins over a group with the same name.
        let exact = catalog
            .find_station(rest, is_child)
            .or_else(|| catalog.find_station(wanted, is_child));
        if let Some(s) = exact {
            return Some(RadioAction::Play(target_of(catalog, s, None, is_child)));
        }
        let group = catalog
            .find_group(wanted, is_child)
            .or_else(|| catalog.find_group(rest, is_child));
        if let Some((name, list)) = group {
            let last = session().map(|r| r.station_id);
            let pick = list
                .iter()
                .find(|s| last.as_deref() == Some(s.id.as_str()))
                .or_else(|| list.first());
            if let Some(s) = pick {
                return Some(RadioAction::Play(target_of(
                    catalog,
                    s,
                    Some(name),
                    is_child,
                )));
            }
        }
    }
    // Гард названий песен: без слова про радио запрос отдаем штатной Алисе.
    if !has_radio_marker(rest) {
        return None;
    }
    catalog
        .find_station(rest, is_child)
        .or_else(|| bare.and_then(|b| catalog.find_station(b, is_child)))
        .map(|s| RadioAction::Play(target_of(catalog, s, None, is_child)))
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
        Ok(ip) => radio::is_public_ip(ip),
        Err(_) => true,
    }
}

/// Команды station-hw и фразы ответа (ru, en).
fn to_device(cmd: &VoiceCommand) -> (Vec<Value>, &'static str, &'static str) {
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
            "Turning on the nightlight.",
        ),
        C::NightlightOff => (
            vec![enc(DeviceCommand::Nightlight {
                enable: false,
                duration_secs: 0,
            })],
            "Ночник выключен.",
            "Nightlight is off.",
        ),
        C::RingColor {
            r,
            g,
            b,
            duration_secs,
        } => (
            vec![led(*r, *g, *b, Priority::Nightlight, *duration_secs)],
            "Включаю подсветку.",
            "Turning on the light ring.",
        ),
        C::RingOff => (
            [Priority::Nightlight, Priority::Pager, Priority::Reminder]
                .map(clear)
                .to_vec(),
            "Подсветка выключена.",
            "Light ring is off.",
        ),
        C::SunriseStart { duration_secs } => (
            vec![enc(DeviceCommand::Sunrise {
                duration_secs: *duration_secs,
            })],
            "Запускаю рассвет.",
            "Starting the sunrise.",
        ),
        C::SunriseStop => (
            vec![clear(Priority::Alarm)],
            "Рассвет остановлен.",
            "Sunrise stopped.",
        ),
        C::AudioOutput(mode) => (
            vec![enc(DeviceCommand::SetAudioOutput(*mode))],
            "Переключаю звук.",
            "Switching audio output.",
        ),
        C::WeatherOnClock | C::ReminderAck => (Vec::new(), "", ""),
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
        let reply = match rq.send().await {
            Ok(r)
                if body.and_then(|b| b.get("type")).and_then(Value::as_str)
                    == Some("nightlight") =>
            {
                let status = r.status();
                super::confirm_nightlight(status, &r.text().await.unwrap_or_default())
            }
            Ok(r) => r
                .error_for_status()
                .map(|_| ())
                .map_err(|e| e.without_url().to_string()),
            Err(e) => Err(e.without_url().to_string()),
        };
        result = result.and(reply);
    }
    result
}

async fn run_hw(
    client: &reqwest::Client,
    cfg: &CompanionConfig,
    targets: &[String],
    cmd: &VoiceCommand,
    lang: Lang,
    active: bool,
) -> VoiceResponse {
    let (mut bodies, mut ru, mut en) = to_device(cmd);
    if *cmd == VoiceCommand::WeatherOnClock {
        let Ok(report) = resolve_default_weather_report(client, cfg).await else {
            return say(
                lang,
                active,
                "Не удалось получить погоду.",
                "Could not get the weather.",
            );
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
        ru = "Показываю погоду на часах.";
        en = "Showing the weather on the clock.";
    }
    for body in &bodies {
        if let Err(reason) = post_all(client, cfg, targets, "/v1/command", Some(body)).await {
            if targets.len() == 1
                && matches!(cmd, VoiceCommand::NightlightOn { .. })
                && reason == super::NIGHTLIGHT_PENDING
            {
                return say(
                    lang,
                    active,
                    super::NIGHTLIGHT_PENDING,
                    "Waiting for the ring to be free to turn on the nightlight.",
                );
            }
            if matches!(
                cmd,
                VoiceCommand::NightlightOn { .. } | VoiceCommand::NightlightOff
            ) {
                return say(
                    lang,
                    active,
                    super::NIGHTLIGHT_UNCONFIRMED,
                    "The speaker did not confirm the nightlight change.",
                );
            }
            return say(
                lang,
                active,
                "Не получилось связаться с колонкой.",
                "Could not reach the speaker.",
            );
        }
    }
    say(lang, active, ru, en)
}

async fn play_target(
    cfg: &CompanionConfig,
    store: &Store,
    relay: &radio::RadioRelay,
    caller: Option<&str>,
    lang: Lang,
    active: bool,
    target: PlayTarget,
) -> VoiceResponse {
    let live = match target.pre_probed {
        Some(url) => Some(url),
        None => radio::pick_live_url(&target.urls, target.trusted).await,
    };
    let url = live.filter(|u| target.trusted || is_safe_public_stream_url(u));
    let Some(url) = url else {
        return say(
            lang,
            active,
            "Эта станция сейчас недоступна.",
            "This station is unavailable right now.",
        );
    };
    let row = RadioSessionRow {
        station_id: target.station_id.clone(),
        station_name: target.name.clone(),
        group_name: target.group,
        stream_url: url.clone(),
        child_safe: target.child_safe,
        updated_at: String::new(),
    };
    if let Err(e) = store.set_radio_session(caller.unwrap_or_default(), &row) {
        tracing::warn!(error = %e, "radio session not saved");
    }
    // В сессии остается адрес источника (для ICY), колонке уходит ссылка релея.
    // LAN-доверие не переходит на другую схему, хост или порт после редиректа.
    let relay_trusted = target.trusted && target.urls.iter().any(|u| radio::same_origin(u, &url));
    let play_url = relay.register_stream(
        cfg.effective_radio_stream_base_url().as_deref(),
        &url,
        relay_trusted,
    );
    let name = target.name;
    VoiceResponse {
        audio: Some(VoiceAudio {
            url: play_url,
            live: true,
            title: name.clone(),
            stream_id: Some(format!("companion:radio:{}", target.station_id)),
        }),
        ..say(
            lang,
            true,
            format!("Включаю радио {name}."),
            format!("Playing {name}."),
        )
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_radio(
    client: &reqwest::Client,
    cfg: &CompanionConfig,
    store: &Store,
    relay: &radio::RadioRelay,
    caller: Option<&str>,
    is_child: bool,
    lang: Lang,
    active: bool,
    action: RadioAction,
) -> VoiceResponse {
    match action {
        RadioAction::Play(target) => {
            play_target(cfg, store, relay, caller, lang, active, target).await
        }
        RadioAction::Search { query, enabled } => {
            if is_child {
                return say(
                    lang,
                    active,
                    "В детском режиме можно слушать только разрешенные станции.",
                    "Only approved stations are available in child mode.",
                );
            }
            let not_found = || {
                say(
                    lang,
                    active,
                    "Не нашла подходящую радиостанцию.",
                    "I could not find a matching radio station.",
                )
            };
            if !enabled {
                return not_found();
            }
            let Ok(candidates) = radio::search_radio_browser(client, &cfg.radio, &query, 5).await
            else {
                return not_found();
            };
            let Some((cand, url)) = radio::pick_live_candidate(&candidates).await else {
                return not_found();
            };
            let name = cand.name.trim().to_string();
            let target = PlayTarget {
                station_id: format!("rb:{}", radio::normalize_key(&name).replace(' ', "-")),
                name,
                group: String::new(),
                urls: vec![url.clone()],
                trusted: false,
                child_safe: false,
                pre_probed: Some(url),
            };
            play_target(cfg, store, relay, caller, lang, active, target).await
        }
        RadioAction::Info {
            session,
            icy,
            trusted,
        } => {
            let Some(row) = session else {
                return say(
                    lang,
                    active,
                    "Радио еще не включали.",
                    "No radio station has been played yet.",
                );
            };
            let name = row.station_name;
            if !icy {
                return say(
                    lang,
                    active,
                    format!("Это радио {name}."),
                    format!("This is {name}."),
                );
            }
            match radio::fetch_icy_title(&row.stream_url, trusted).await {
                Some(title) => say(
                    lang,
                    active,
                    format!("Сейчас играет {title}."),
                    format!("Now playing {title}."),
                ),
                None => say(
                    lang,
                    active,
                    format!("Название трека неизвестно, это радио {name}."),
                    format!("The track title is unknown, this is {name}."),
                ),
            }
        }
    }
}

async fn ack_reminders(
    client: &reqwest::Client,
    cfg: &CompanionConfig,
    store: &Store,
    caller: Option<&str>,
    is_child: bool,
    lang: Lang,
    active: bool,
) -> VoiceResponse {
    if store.ack_all_fired_for_station(caller, is_child).is_err() {
        return say(
            lang,
            active,
            "Не удалось закрыть напоминания.",
            "Could not dismiss the reminders.",
        );
    }
    // Отметка в хранилище уже сделана, сигнал на колонке гасим по возможности.
    let targets = cfg.resolve_station_hw_targets(caller);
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
    if post_all(client, cfg, &ack_targets, "/v1/ack", None)
        .await
        .is_ok()
    {
        say(lang, active, "Напоминания закрыты.", "Reminders dismissed.")
    } else {
        say(
            lang,
            active,
            "Напоминания отмечены, но колонка не ответила.",
            "Reminders dismissed, but the speaker did not respond.",
        )
    }
}

pub async fn handle_voice(
    client: &reqwest::Client,
    cfg: &CompanionConfig,
    store: &Store,
    catalog: &RadioCatalogHandle,
    relay: &radio::RadioRelay,
    caller_station: Option<&str>,
    req: VoiceRequest,
) -> VoiceResponse {
    let active = req.active;
    let lang = detect_lang(
        &req.text,
        req.lang.as_deref(),
        cfg.default_language.as_deref(),
    );
    let caller = caller_station.map(str::trim).filter(|s| !s.is_empty());
    // None означает ошибку SQLite: тогда выполнять команду нельзя.
    let lookup = match caller {
        Some(a) => store
            .get_station_profile(a, cfg.default_station_profile)
            .ok(),
        None => Some(cfg.default_station_profile),
    };
    // dry_run и боевой запуск при ошибке считают профиль детским.
    let is_child = lookup.unwrap_or(StationProfile::Child) == StationProfile::Child;

    let command = classify_voice_command(&req.text);
    let action = if command.is_some() {
        None
    } else {
        resolve_radio_action(
            &catalog.snapshot(),
            store,
            cfg,
            caller,
            is_child,
            active,
            &req.text,
        )
    };
    if command.is_none() && action.is_none() {
        return VoiceResponse {
            active,
            ..Default::default()
        };
    }
    if req.dry_run {
        return VoiceResponse {
            handled: true,
            active,
            ..Default::default()
        };
    }
    if lookup.is_none() || (is_child && caller.is_none()) {
        return say(
            lang,
            active,
            "Не могу определить колонку, команда не выполнена.",
            "I cannot verify this speaker, so the command was not run.",
        );
    }
    if let Some(action) = action {
        return run_radio(
            client, cfg, store, relay, caller, is_child, lang, active, action,
        )
        .await;
    }
    let Some(cmd) = command else {
        return VoiceResponse {
            active,
            ..Default::default()
        };
    };
    if cmd == VoiceCommand::ReminderAck {
        return ack_reminders(client, cfg, store, caller, is_child, lang, active).await;
    }
    match cfg.resolve_station_hw_targets(caller) {
        Ok(t) => run_hw(client, cfg, &t, &cmd, lang, active).await,
        Err(_) => say(
            lang,
            active,
            "Колонка не настроена.",
            "The speaker is not configured.",
        ),
    }
}

// Число аргументов run_radio оправдано: это внутренний диспетчер.
#[allow(dead_code)]
const _: () = ();

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::header::CONTENT_TYPE;
    use axum::routing::get;
    use axum::Router;
    use std::path::PathBuf;
    use VoiceCommand as C;

    fn check(text: &str, want: C) {
        assert_eq!(classify_voice_command(text), Some(want), "{text}");
    }

    #[tokio::test]
    async fn rejected_nightlight_never_announces_success() {
        let app = Router::new().route(
            "/v1/command",
            axum::routing::post(|| async { r#"{"ok":false}"# }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let cfg = CompanionConfig::from_toml("").unwrap();
        let client = reqwest::Client::new();
        for cmd in [C::NightlightOn { duration_secs: 120 }, C::NightlightOff] {
            let response = run_hw(
                &client,
                &cfg,
                std::slice::from_ref(&base),
                &cmd,
                Lang::Ru,
                false,
            )
            .await;
            assert_eq!(response.speech, super::super::NIGHTLIGHT_UNCONFIRMED);
        }
        let cmd = DeviceCommand::Nightlight {
            enable: true,
            duration_secs: 120,
        };
        assert!(super::super::send_device_command(
            &client,
            None,
            &base,
            &cmd,
            Duration::from_secs(2)
        )
        .await
        .is_err());
        server.abort();
    }

    struct Fixture {
        cfg: CompanionConfig,
        store: Store,
        catalog: RadioCatalogHandle,
        relay: radio::RadioRelay,
        dir: PathBuf,
        server: tokio::task::JoinHandle<()>,
        base: String,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            self.server.abort();
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn playlist(base: &str, extra_first: bool) -> String {
        let mut entries = vec![
            ("разговорное", "Маяк", "false"),
            ("разговорное", "Вести", "false"),
            ("разговорное", "Бизнес ФМ", "false"),
            ("talk", "Business FM", "false"),
            ("talk", "Talk One", "false"),
            ("дети", "Сказка", "true"),
        ];
        if extra_first {
            entries.insert(0, ("прочее", "Новая", "false"));
        }
        let mut out = String::from("#EXTM3U\n");
        for (i, (group, name, safe)) in entries.iter().enumerate() {
            out.push_str(&format!(
                "#EXTINF:-1 group-title=\"{group}\" child-safe=\"{safe}\",{name}\n{base}/s{}\n",
                if extra_first { i + 100 } else { i }
            ));
        }
        out
    }

    async fn fixture(tag: &str, profile: StationProfile) -> Fixture {
        let app = Router::new().route(
            "/{name}",
            get(|| async { ([(CONTENT_TYPE, "audio/mpeg")], vec![0u8; 4096]) }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let base = format!("http://{}", listener.local_addr().expect("addr"));
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        // nosemgrep: rust.lang.security.temp-dir.temp-dir -- test-only temporary directory
        let dir = std::env::temp_dir().join(format!("voice-radio-{}-{tag}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        std::fs::write(dir.join("test.m3u8"), playlist(&base, false)).expect("playlist");
        let mut cfg = CompanionConfig::from_toml("").expect("default config");
        cfg.default_station_profile = profile;
        Fixture {
            cfg,
            store: Store::open_in_memory().expect("store"),
            catalog: RadioCatalogHandle::load_from_dir(&dir),
            relay: radio::RadioRelay::new(),
            dir,
            server,
            base,
        }
    }

    impl Fixture {
        async fn ask(&self, text: &str, active: bool, dry_run: bool) -> VoiceResponse {
            let req = VoiceRequest {
                text: text.into(),
                speaker: None,
                active,
                dry_run,
                lang: None,
            };
            handle_voice(
                &reqwest::Client::new(),
                &self.cfg,
                &self.store,
                &self.catalog,
                &self.relay,
                Some("kitchen"),
                req,
            )
            .await
        }
    }

    #[tokio::test]
    async fn infinitive_russian_commands() {
        check(
            "включить теплый ночник",
            C::NightlightOn { duration_secs: 120 },
        );
        check("выключить ночник", C::NightlightOff);
        check("показать погоду на часах", C::WeatherOnClock);
        check(
            "запустить рассвет",
            C::SunriseStart {
                duration_secs: 1800,
            },
        );
        check("остановить рассвет", C::SunriseStop);
        check("закрыть все напоминания", C::ReminderAck);
        check(
            "переключить на наушники",
            C::AudioOutput(AudioOutputMode::BluetoothHeadphones),
        );

        let f = fixture("infinitive", StationProfile::Adult).await;
        let text = "Алиса, включить разговорное радио";
        assert!(f.ask(text, false, true).await.handled);
        let played = f.ask(text, false, false).await;
        assert!(played.active && played.audio.is_some());
        assert!(
            f.ask("включить интернет радио jazz", false, true)
                .await
                .handled
        );
    }

    #[tokio::test]
    async fn relay_rewrites_audio_url_but_preserves_session_upstream_url() {
        let mut f = fixture("relay", StationProfile::Adult).await;
        f.cfg.radio.stream_base_url = Some("http://198.51.100.10:18105".into());
        let resp = f.ask("включи радио Маяк", false, false).await;
        let url = resp.audio.expect("audio").url;
        let ticket = url
            .strip_prefix("http://198.51.100.10:18105/v1/radio/stream/")
            .expect("relay url");
        assert!(ticket.ends_with(".mp3"), "{url}");
        let session = f
            .store
            .get_radio_session("kitchen")
            .expect("store")
            .expect("session");
        assert_eq!(session.stream_url, format!("{}/s0", f.base));
        let entry = f.relay.lookup(ticket).expect("ticket");
        assert_eq!(entry.upstream_url, session.stream_url);
        assert!(entry.trusted_local);
    }

    #[test]
    fn hardware_commands_ru_and_en() {
        check(
            "Алиса, включи ночник!",
            C::NightlightOn { duration_secs: 120 },
        );
        check(
            "turn on nightlight for 5 minutes",
            C::NightlightOn { duration_secs: 300 },
        );
        check(
            "включи синюю подсветку на час",
            C::RingColor {
                r: 0,
                g: 0,
                b: 255,
                duration_secs: 3600,
            },
        );
        check(
            "set ring to red for an hour",
            C::RingColor {
                r: 255,
                g: 0,
                b: 0,
                duration_secs: 3600,
            },
        );
        check("turn off ring", C::RingOff);
        check("stop sunrise", C::SunriseStop);
        check("show weather on clock", C::WeatherOnClock);
        check(
            "switch to headphones",
            C::AudioOutput(AudioOutputMode::BluetoothHeadphones),
        );
        check("dismiss reminders please", C::ReminderAck);
        check("закрой все напоминания", C::ReminderAck);
        assert_eq!(
            normalize_voice_text("Пожалуйста, т\u{451}плый ночник."),
            "теплый ночник"
        );
    }

    #[test]
    fn language_detection() {
        assert_eq!(detect_lang("play", Some("ru-RU"), None), Lang::Ru);
        assert_eq!(detect_lang("включи", None, None), Lang::Ru);
        assert_eq!(detect_lang("play", None, Some("ru")), Lang::En);
        assert_eq!(detect_lang("101", None, Some("ru")), Lang::Ru);
        assert_eq!(detect_lang("101", None, None), Lang::En);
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

    #[tokio::test]
    async fn apple_guard_song_guard_and_stop() {
        let f = fixture("guards", StationProfile::Adult).await;
        assert!(f.ask("найди радио теплая волна", false, true).await.handled);
        for t in [
            "включи эпл мьюзик",
            "play apple music",
            "включи Маяк",
            "стоп",
            "stop",
            "пауза",
            "pause",
        ] {
            assert!(!f.ask(t, true, true).await.handled, "{t}");
        }
        for t in ["включи радио Маяк", "включи Бизнес ФМ", "play Business FM"]
        {
            assert!(f.ask(t, false, true).await.handled, "{t}");
        }
        for t in ["включи радио Неизвестное", "play Unknown FM"] {
            assert!(!f.ask(t, false, true).await.handled, "{t}");
        }
    }

    #[tokio::test]
    async fn group_play_cycle_and_reload() {
        let f = fixture("cycle", StationProfile::Adult).await;
        for start in ["включи разговорное радио", "play talk radio"] {
            let first = f.ask(start, false, false).await;
            assert!(first.active, "{start}");
            let first_id = first.audio.and_then(|a| a.stream_id).expect(start);
            let next = f.ask("следующая станция", true, false).await;
            let next_id = next.audio.and_then(|a| a.stream_id).expect(start);
            assert_ne!(first_id, next_id);
        }

        std::fs::write(f.dir.join("test.m3u8"), playlist(&f.base, true)).expect("playlist");
        f.catalog
            .replace(RadioCatalogHandle::load_from_dir(&f.dir).snapshot());
        let after = f.ask("дальше", true, false).await;
        assert!(after.active && after.audio.is_some());
        assert!(!f.ask("дальше", false, true).await.handled);

        let info = f.ask("what station is this", true, false).await;
        assert!(info.handled && info.active && info.audio.is_none());

        let light = f.ask("включи ночник", true, false).await;
        assert!(light.handled && light.active);
    }

    #[tokio::test]
    async fn exact_station_beats_same_name_group() {
        let f = fixture("exact", StationProfile::Adult).await;
        let list = format!(
            "#EXTM3U\n#EXTINF:-1 group-title=\"jazz\",Other\n{0}/a\n#EXTINF:-1 group-title=\"jazz\",Radio Jazz\n{0}/b\n",
            f.base
        );
        std::fs::write(f.dir.join("test.m3u8"), list).expect("playlist");
        f.catalog
            .replace(RadioCatalogHandle::load_from_dir(&f.dir).snapshot());
        let res = f.ask("play radio jazz", false, false).await;
        assert_eq!(
            res.audio.and_then(|a| a.stream_id).as_deref(),
            Some("companion:radio:radio-jazz")
        );
    }

    #[tokio::test]
    async fn imported_station_is_not_lan_trusted() {
        let f = fixture("lan", StationProfile::Adult).await;
        let list = format!(
            "#EXTM3U\n#EXTINF:-1 tvg-id=\"x\" rb-uuid=\"u\",X\n{}/x\n",
            f.base
        );
        std::fs::write(f.dir.join("test.m3u8"), list).expect("playlist");
        let catalog = RadioCatalogHandle::load_from_dir(&f.dir).snapshot();
        let station = catalog.by_id("x", false).expect("station");
        assert!(!target_of(&catalog, station, None, false).trusted);
    }

    #[tokio::test]
    async fn child_profile_is_restricted() {
        let f = fixture("child", StationProfile::Child).await;
        assert!(f.ask("find radio jazz", false, true).await.handled);
        let refused = f.ask("find radio jazz", false, false).await;
        assert!(refused.handled && refused.audio.is_none());
        assert!(!f.ask("включи радио Маяк", false, true).await.handled);
        let ok = f.ask("включи радио Сказка", false, false).await;
        assert!(ok.audio.is_some() && ok.active);
    }
}
