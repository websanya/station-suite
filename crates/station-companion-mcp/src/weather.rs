//! Ambient weather + air-quality sync and detailed weather reports via Open-Meteo.
//!
//! Reads optional Yandex Home coordinates per station from `station-hw /status.json`
//! (with `weather_default_lat`/`lon` fallback), respects `weather_quiet_hours`
//! (e.g. `"23:00-07:00"`), and pushes `Priority::Weather` clock frames:
//! `"actual"`, `"actual|feels"` (when `|feels - actual| >= 2°C`), or
//! `"actual|feels|A 85"` (when European AQI >= threshold, default 60).

use std::collections::HashMap;
use std::time::Duration;

use jiff::tz::Offset;
use jiff::Timestamp;
use station_protocol::{ClockRequest, DeviceCommand, Priority};

use crate::config::CompanionConfig;

const WEATHER_POLL_SECS: u64 = 900;
const WEATHER_TTL_SECS: u64 = 1800;
const FEELS_LIKE_MIN_DIFF_C: i32 = 2;
const DEFAULT_AQI_THRESHOLD: u32 = 60;

#[derive(Debug, Clone)]
pub struct WeatherReport {
    pub temp_c: f64,
    pub apparent_c: Option<f64>,
    pub wind_ms: Option<f64>,
    pub pressure_mmhg: Option<i32>,
    pub precip_prob_12h: Option<u32>,
    pub european_aqi: Option<u32>,
    pub pm2_5: Option<f64>,
}

/// Format `"actual"`, `"actual|feels"`, or `"actual|feels|A 85"` based on thresholds.
pub fn format_weather_payload(
    temp_c: f64,
    apparent_c: Option<f64>,
    aqi: Option<u32>,
    aqi_threshold: u32,
) -> String {
    let actual = temp_c.round() as i32;
    let mut parts = vec![actual.to_string()];
    if let Some(app) = apparent_c {
        let feels = app.round() as i32;
        if (feels - actual).abs() >= FEELS_LIKE_MIN_DIFF_C {
            parts.push(feels.to_string());
        }
    }
    if let Some(val) = aqi {
        if val >= aqi_threshold {
            parts.push(format!("A{:>3}", val.min(999)));
        }
    }
    parts.join("|")
}

/// Parse `"HH:MM-HH:MM"` quiet window and check if `now_minutes` (0..1440) is inside.
pub fn is_in_quiet_hours(window: &str, now_minutes: u32) -> bool {
    let Some((start_s, end_s)) = window.trim().split_once('-') else {
        return false;
    };
    let parse_hm = |s: &str| -> Option<u32> {
        let (h, m) = s.trim().split_once(':')?;
        let hh: u32 = h.parse().ok()?;
        let mm: u32 = m.parse().ok()?;
        if hh <= 23 && mm <= 59 {
            Some(hh * 60 + mm)
        } else {
            None
        }
    };
    let (Some(start), Some(end)) = (parse_hm(start_s), parse_hm(end_s)) else {
        return false;
    };
    if start == end {
        return false;
    }
    if start < end {
        now_minutes >= start && now_minutes < end
    } else {
        // Overnight window (e.g. 23:00-07:00)
        now_minutes >= start || now_minutes < end
    }
}

/// Map common IANA timezone names (or `±HH:MM`) to a fixed UTC offset in seconds.
pub(crate) fn tz_offset_secs(tz: &str) -> i32 {
    match tz.trim() {
        "Asia/Yekaterinburg" | "YEKT" => 5 * 3600,
        "Europe/Moscow" | "MSK" => 3 * 3600,
        "Europe/Samara" => 4 * 3600,
        "Asia/Omsk" => 6 * 3600,
        "Asia/Novosibirsk" | "Asia/Krasnoyarsk" => 7 * 3600,
        "Asia/Irkutsk" => 8 * 3600,
        "Asia/Vladivostok" => 10 * 3600,
        "UTC" | "GMT" | "" => 0,
        other => {
            // Support "+05:00" / "-04:00"
            if let Some(sign) = other.chars().next().filter(|&c| c == '+' || c == '-') {
                if let Some((h, m)) = other[1..].split_once(':') {
                    if let (Ok(hh), Ok(mm)) = (h.parse::<i32>(), m.parse::<i32>()) {
                        let secs = hh * 3600 + mm * 60;
                        return if sign == '-' { -secs } else { secs };
                    }
                }
            }
            0
        }
    }
}

pub(crate) fn current_local_minutes(tz: &str) -> u32 {
    let offset = Offset::from_seconds(tz_offset_secs(tz)).unwrap_or(Offset::UTC);
    let local = offset.to_datetime(Timestamp::now());
    u32::from(local.hour().unsigned_abs()) * 60 + u32::from(local.minute().unsigned_abs())
}

pub fn parse_open_meteo_report(
    weather_body: &str,
    aqi_body: Option<&str>,
) -> Option<WeatherReport> {
    let v: serde_json::Value = serde_json::from_str(weather_body).ok()?;
    let cur = v.get("current")?;
    let temp_c = cur.get("temperature_2m")?.as_f64()?;
    if !temp_c.is_finite() {
        return None;
    }
    let apparent_c = cur
        .get("apparent_temperature")
        .and_then(|x| x.as_f64())
        .filter(|x| x.is_finite());
    let wind_ms = cur
        .get("wind_speed_10m")
        .and_then(|x| x.as_f64())
        .filter(|x| x.is_finite());
    let pressure_mmhg = cur
        .get("surface_pressure")
        .and_then(|x| x.as_f64())
        .filter(|x| x.is_finite() && *x > 500.0)
        .map(|hpa| (hpa / 1.33322).round() as i32);
    let precip_prob_12h = v
        .get("hourly")
        .and_then(|h| h.get("precipitation_probability"))
        .and_then(|a| a.as_array())
        .map(|arr| {
            arr.iter()
                .take(12)
                .filter_map(|x| x.as_u64())
                .max()
                .unwrap_or(0) as u32
        });

    let (european_aqi, pm2_5) = aqi_body
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
        .and_then(|av| {
            let ac = av.get("current")?;
            let aqi = ac
                .get("european_aqi")
                .and_then(|x| x.as_u64())
                .map(|x| x as u32);
            let pm = ac
                .get("pm2_5")
                .and_then(|x| x.as_f64())
                .filter(|x| x.is_finite());
            Some((aqi, pm))
        })
        .unwrap_or((None, None));

    Some(WeatherReport {
        temp_c,
        apparent_c,
        wind_ms,
        pressure_mmhg,
        precip_prob_12h,
        european_aqi,
        pm2_5,
    })
}

pub fn aqi_label_ru(aqi: u32) -> &'static str {
    match aqi {
        0..=19 => "отличный",
        20..=39 => "хороший",
        40..=59 => "умеренный",
        60..=79 => "плохой (повышенное загрязнение)",
        80..=99 => "очень плохой (смог)",
        _ => "опасный (сильный смог)",
    }
}

pub fn format_report_ru(r: &WeatherReport) -> String {
    let mut lines = Vec::new();
    let t = r.temp_c.round() as i32;
    if let Some(app) = r.apparent_c {
        lines.push(format!(
            "Температура: {t}°C (ощущается как {}°C)",
            app.round() as i32
        ));
    } else {
        lines.push(format!("Температура: {t}°C"));
    }
    if let Some(w) = r.wind_ms {
        lines.push(format!("Ветер: {:.1} м/с", w));
    }
    if let Some(p) = r.pressure_mmhg {
        lines.push(format!("Давление: {p} мм рт. ст."));
    }
    if let Some(pp) = r.precip_prob_12h {
        lines.push(format!("Вероятность осадков в ближайшие 12 ч: {pp}%"));
    }
    if let Some(aqi) = r.european_aqi {
        let pm = r
            .pm2_5
            .map(|v| format!(", PM2.5: {v:.1} мкг/м³"))
            .unwrap_or_default();
        lines.push(format!(
            "Качество воздуха (European AQI): {aqi} — {}{pm}",
            aqi_label_ru(aqi)
        ));
    }
    lines.join("\n")
}

pub fn parse_station_location(body: &str) -> Option<(f64, f64)> {
    let v: serde_json::Value = serde_json::from_str(body).ok()?;
    let loc = v.get("location")?;
    let lat = loc.get("lat")?.as_f64()?;
    let lon = loc.get("lon")?.as_f64()?;
    if lat.is_finite()
        && lon.is_finite()
        && (-90.0..=90.0).contains(&lat)
        && (-180.0..=180.0).contains(&lon)
        && !(lat == 0.0 && lon == 0.0)
    {
        Some((lat, lon))
    } else {
        None
    }
}

async fn fetch_station_location(client: &reqwest::Client, url: &str) -> Option<(f64, f64)> {
    let resp = client
        .get(format!("{url}/status.json"))
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let text = resp.text().await.ok()?;
    parse_station_location(&text)
}

pub async fn fetch_weather_report(
    client: &reqwest::Client,
    lat: f64,
    lon: f64,
) -> Option<WeatherReport> {
    let weather_url = format!(
        "https://api.open-meteo.com/v1/forecast?latitude={lat:.4}&longitude={lon:.4}&current=temperature_2m,apparent_temperature,wind_speed_10m,surface_pressure&hourly=precipitation_probability&wind_speed_unit=ms&forecast_days=1"
    );
    let aqi_url = format!(
        "https://air-quality-api.open-meteo.com/v1/air-quality?latitude={lat:.4}&longitude={lon:.4}&current=european_aqi,pm2_5"
    );

    let w_resp = client
        .get(&weather_url)
        .timeout(Duration::from_secs(8))
        .send()
        .await
        .map_err(|e| tracing::warn!(error = %e.without_url(), "open-meteo fetch failed"))
        .ok()?;
    if !w_resp.status().is_success() {
        tracing::warn!(status = %w_resp.status(), "open-meteo http error");
        return None;
    }
    let w_text = w_resp
        .text()
        .await
        .map_err(|e| tracing::warn!(error = %e.without_url(), "open-meteo body read failed"))
        .ok()?;

    let aqi_text = match client
        .get(&aqi_url)
        .timeout(Duration::from_secs(6))
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => r.text().await.ok(),
        Ok(r) => {
            tracing::debug!(status = %r.status(), "open-meteo aqi http error");
            None
        }
        Err(e) => {
            tracing::debug!(error = %e.without_url(), "open-meteo aqi fetch failed");
            None
        }
    };

    parse_open_meteo_report(&w_text, aqi_text.as_deref())
}

pub async fn resolve_default_weather_report(
    client: &reqwest::Client,
    cfg: &CompanionConfig,
) -> Result<WeatherReport, String> {
    // Prefer first station's Yandex Home location if set, else config default.
    let mut coords = None;
    if let Some(first) = cfg.weather_targets().first() {
        coords = fetch_station_location(client, first.trim_end_matches('/')).await;
    }
    let (lat, lon) = coords
        .or_else(|| Some((cfg.weather_default_lat?, cfg.weather_default_lon?)))
        .ok_or("weather coordinates not configured")?;
    fetch_weather_report(client, lat, lon)
        .await
        .ok_or_else(|| "failed to fetch weather from Open-Meteo".to_string())
}

pub async fn sync_weather_once(client: &reqwest::Client, cfg: &CompanionConfig) {
    let targets = cfg.weather_targets();
    if targets.is_empty() {
        return;
    }
    if let Some(quiet) = cfg.effective_quiet_hours() {
        if is_in_quiet_hours(quiet, current_local_minutes(&cfg.timezone)) {
            tracing::debug!(quiet_hours = %quiet, "weather screen push paused during quiet hours");
            return;
        }
    }
    let aqi_threshold = cfg.weather_aqi_threshold.unwrap_or(DEFAULT_AQI_THRESHOLD);
    let mut cache: HashMap<(i64, i64), WeatherReport> = HashMap::new();

    for url in &targets {
        let base = url.trim_end_matches('/');
        let (lat, lon) = match fetch_station_location(client, base).await {
            Some(ll) => ll,
            None => match (cfg.weather_default_lat, cfg.weather_default_lon) {
                (Some(lat), Some(lon)) => (lat, lon),
                _ => continue,
            },
        };
        let key = ((lat * 100.0).round() as i64, (lon * 100.0).round() as i64);
        let report = if let Some(r) = cache.get(&key) {
            r.clone()
        } else {
            match fetch_weather_report(client, lat, lon).await {
                Some(r) => {
                    cache.insert(key, r.clone());
                    r
                }
                None => continue,
            }
        };
        let payload = format_weather_payload(
            report.temp_c,
            report.apparent_c,
            report.european_aqi,
            aqi_threshold,
        );
        let cmd = DeviceCommand::Clock(ClockRequest {
            text: payload.clone(),
            show_degree: true,
            priority: Priority::Weather,
            ttl_secs: WEATHER_TTL_SECS,
        });
        let mut req = client
            .post(format!("{base}/v1/command"))
            .timeout(Duration::from_secs(5))
            .json(&cmd);
        if let Some(tok) = cfg.station_hw_token() {
            req = req.bearer_auth(tok);
        }
        match req.send().await {
            Ok(resp) if resp.status().is_success() => {
                tracing::info!(
                    url = %base,
                    temp_c = report.temp_c,
                    apparent_c = ?report.apparent_c,
                    aqi = ?report.european_aqi,
                    payload = %payload,
                    "ambient weather pushed"
                );
            }
            Ok(resp) => {
                tracing::warn!(url = %base, status = %resp.status(), "weather push rejected")
            }
            Err(e) => tracing::warn!(url = %base, error = %e.without_url(), "weather push failed"),
        }
    }
}

pub async fn run_weather_loop(client: reqwest::Client, cfg: CompanionConfig) {
    let initial = if std::env::var("STATION_WEATHER_DELAY_START").as_deref() == Ok("1") {
        WEATHER_POLL_SECS
    } else {
        5
    };
    tokio::time::sleep(Duration::from_secs(initial)).await;
    loop {
        sync_weather_once(&client, &cfg).await;
        tokio::time::sleep(Duration::from_secs(WEATHER_POLL_SECS)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_payload_with_feels_and_aqi() {
        assert_eq!(
            format_weather_payload(-12.7, Some(-13.4), Some(27), 60),
            "-13"
        );
        assert_eq!(
            format_weather_payload(-12.7, Some(-18.1), Some(27), 60),
            "-13|-18"
        );
        assert_eq!(
            format_weather_payload(-12.7, Some(-18.1), Some(85), 60),
            "-13|-18|A 85"
        );
        assert_eq!(
            format_weather_payload(10.0, Some(10.2), Some(112), 60),
            "10|A112"
        );
    }

    #[test]
    fn quiet_hours_overnight_and_daytime() {
        assert!(is_in_quiet_hours("23:00-07:00", 23 * 60 + 30));
        assert!(is_in_quiet_hours("23:00-07:00", 0));
        assert!(is_in_quiet_hours("23:00-07:00", 6 * 60 + 59));
        assert!(!is_in_quiet_hours("23:00-07:00", 7 * 60));
        assert!(!is_in_quiet_hours("23:00-07:00", 14 * 60));
        assert!(is_in_quiet_hours("01:00-05:00", 3 * 60));
        assert!(!is_in_quiet_hours("01:00-05:00", 6 * 60));
    }

    #[test]
    fn parse_open_meteo_full_report() {
        let w = r#"{"current":{"temperature_2m":-12.7,"apparent_temperature":-18.1,"wind_speed_10m":4.2,"surface_pressure":1000.0},"hourly":{"precipitation_probability":[10,25,60,5]}}"#;
        let a = r#"{"current":{"european_aqi":72,"pm2_5":19.5}}"#;
        let r = parse_open_meteo_report(w, Some(a)).unwrap();
        assert_eq!(r.temp_c, -12.7);
        assert_eq!(r.apparent_c, Some(-18.1));
        assert_eq!(r.wind_ms, Some(4.2));
        assert_eq!(r.pressure_mmhg, Some(750));
        assert_eq!(r.precip_prob_12h, Some(60));
        assert_eq!(r.european_aqi, Some(72));
        assert_eq!(r.pm2_5, Some(19.5));
        let ru = format_report_ru(&r);
        assert!(ru.contains("-13°C"));
        assert!(ru.contains("750 мм рт. ст."));
        assert!(ru.contains("72"));
    }

    #[test]
    fn parse_station_location_json() {
        assert_eq!(
            parse_station_location(r#"{"location":{"lat":55.75,"lon":37.62}}"#),
            Some((55.75, 37.62))
        );
        assert_eq!(
            parse_station_location(r#"{"location":{"lat":0.0,"lon":0.0}}"#),
            None
        );
        assert_eq!(parse_station_location(r#"{"location":null}"#), None);
    }
}
