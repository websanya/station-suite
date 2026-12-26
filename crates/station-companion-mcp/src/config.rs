//! Конфигурация station-companion-mcp (TOML).
//!
//! Секреты НИКОГДА не читаются из TOML: только из переменных окружения
//! (`RSS_BRIDGE_TOKEN`, `STATION_HW_TOKEN`, `TG_RSS_TOKEN`, `COMPANION_MCP_TOKEN`,
//! а также env-имя из `telegram_bot_token_env` и `bearer_token_env` у фидов).

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::Path;

use serde::{Deserialize, Serialize};

pub const RSS_BRIDGE_TOKEN_ENV: &str = "RSS_BRIDGE_TOKEN";
pub const STATION_HW_TOKEN_ENV: &str = "STATION_HW_TOKEN";
pub const TG_RSS_TOKEN_ENV: &str = "TG_RSS_TOKEN";

fn default_listen() -> String {
    // Fix #8: ноль приватных IP в OSS-коде — только loopback по умолчанию.
    "127.0.0.1:18105".to_string()
}

fn default_timezone() -> String {
    "UTC".to_string()
}

fn default_db_path() -> String {
    "/var/lib/station-companion/state.db".to_string()
}

fn default_telegram_bot_token_env() -> String {
    "TELEGRAM_BOT_TOKEN".to_string()
}

fn default_true() -> bool {
    true
}

fn default_radio_mirrors() -> Vec<String> {
    vec![
        "https://de1.api.radio-browser.info".to_string(),
        "https://fi1.api.radio-browser.info".to_string(),
        "https://at1.api.radio-browser.info".to_string(),
    ]
}

/// Профиль станции: взрослый или детский. Управляет adult-фильтрацией фидов
/// в дайджесте и видимостью напоминаний.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StationProfile {
    #[default]
    Adult,
    Child,
}

#[allow(dead_code)]
impl StationProfile {
    pub fn as_str(&self) -> &'static str {
        match self {
            StationProfile::Adult => "adult",
            StationProfile::Child => "child",
        }
    }

    pub fn parse_str(s: &str) -> Option<Self> {
        match s.trim().to_lowercase().as_str() {
            "adult" => Some(StationProfile::Adult),
            "child" => Some(StationProfile::Child),
            _ => None,
        }
    }
}

/// Источник фидов/лент companion-контура.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeedKind {
    Rss,
    TelegramBridge,
    MtprotoRss,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FeedConfig {
    pub name: String,
    #[serde(default)]
    pub rubric: String,
    pub target: String,
    pub kind: FeedKind,
    /// Фид только для взрослых: скрывается при include_adult == false.
    #[serde(default)]
    pub adult: bool,
    /// Имя переменной окружения с bearer-токеном фида (опционально).
    #[serde(default)]
    pub bearer_token_env: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(not(feature = "telegram"), allow(dead_code))]
pub struct ContactConfig {
    pub alias: String,
    pub display_name: String,
    pub telegram_chat_id: i64,
}

/// Radio directory and search configuration.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RadioConfig {
    pub dir: Option<String>,
    #[serde(default = "default_true")]
    pub search: bool,
    pub country: Option<String>,
    pub mirrors: Vec<String>,
    /// Proxy streams through the companion and cut out ICY metadata.
    #[serde(default = "default_true")]
    pub relay: bool,
    /// Speaker-facing base URL of the relay; derived from `listen` when unset.
    pub stream_base_url: Option<String>,
}

impl Default for RadioConfig {
    fn default() -> Self {
        Self {
            dir: None,
            search: true,
            country: None,
            mirrors: default_radio_mirrors(),
            relay: true,
            stream_base_url: None,
        }
    }
}

/// Checks a relay base URL and returns it without trailing slashes.
pub fn validate_stream_base_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("radio.stream_base_url must be a non-empty URL without spaces".to_string());
    }
    let url = reqwest::Url::parse(trimmed).map_err(|e| format!("radio.stream_base_url: {e}"))?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none_or(str::is_empty) {
        return Err("radio.stream_base_url must be an http(s) URL with a host".to_string());
    }
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(
            "radio.stream_base_url must not contain credentials, query or fragment".to_string(),
        );
    }
    Ok(trimmed.trim_end_matches('/').to_string())
}

#[derive(Debug, Clone, Deserialize)]
pub struct CompanionConfig {
    #[serde(default = "default_listen")]
    pub listen: String,

    #[serde(default = "default_timezone")]
    pub timezone: String,

    #[serde(default = "default_db_path")]
    pub db_path: String,

    pub rss_bridge_base_url: Option<String>,
    /// Базовый URL MtprotoRss-сервиса: к нему дописывается `feed.target`,
    /// если target не является полным http(s):// URL.
    pub mtproto_rss_base_url: Option<String>,
    #[allow(dead_code)]
    pub snapcast_rpc_url: Option<String>,
    pub station_hw_url: Option<String>,
    /// Мультистанция: алиас -> URL station-hw.
    #[serde(default)]
    pub station_hw_urls: BTreeMap<String, String>,
    #[cfg_attr(not(feature = "telegram"), allow(dead_code))]
    pub telegram_proxy_url: Option<String>,

    #[serde(default = "default_telegram_bot_token_env")]
    #[cfg_attr(not(feature = "telegram"), allow(dead_code))]
    pub telegram_bot_token_env: String,

    /// Профиль станции по умолчанию: "adult" или "child".
    #[serde(default)]
    pub default_station_profile: StationProfile,

    /// Optional language: "en" or "ru".
    #[serde(default)]
    pub default_language: Option<String>,

    #[serde(default)]
    pub radio: RadioConfig,

    #[serde(default)]
    pub feeds: Vec<FeedConfig>,

    #[serde(default)]
    #[cfg_attr(not(feature = "telegram"), allow(dead_code))]
    pub contacts: Vec<ContactConfig>,

    #[serde(default)]
    pub weather_station_urls: Vec<String>,
    pub weather_default_lat: Option<f64>,
    pub weather_default_lon: Option<f64>,
    /// Optional quiet window like `"23:00-07:00"` (local time) when screen weather cycle pauses.
    pub weather_quiet_hours: Option<String>,
    /// Тихие часы companion-контура в формате `"23:00-07:00"` (локальное время);
    /// перекрывает legacy `weather_quiet_hours`.
    pub quiet_hours: Option<String>,
    /// European AQI threshold to display `A<val>` on the speaker clock (default 60).
    pub weather_aqi_threshold: Option<u32>,
    /// Звук напоминаний: URL или локальный путь.
    pub reminder_chime_url_or_path: Option<String>,
}

fn token_from_env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

impl CompanionConfig {
    pub fn from_toml(raw: &str) -> Result<Self, toml::de::Error> {
        toml::from_str(raw)
    }

    pub fn from_file(path: &Path) -> Result<Self, String> {
        let raw =
            std::fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
        let cfg = Self::from_toml(&raw).map_err(|e| format!("parse {}: {e}", path.display()))?;
        cfg.validate()
            .map_err(|e| format!("invalid {}: {e}", path.display()))?;
        Ok(cfg)
    }

    /// Semantic checks that serde cannot express.
    pub fn validate(&self) -> Result<(), String> {
        if let Some(raw) = self.radio.stream_base_url.as_deref() {
            validate_stream_base_url(raw)?;
        }
        Ok(())
    }

    /// Base URL handed to speakers for relayed streams; `None` keeps upstream URLs.
    pub fn effective_radio_stream_base_url(&self) -> Option<String> {
        if !self.radio.relay {
            return None;
        }
        if let Some(raw) = self.radio.stream_base_url.as_deref() {
            return validate_stream_base_url(raw).ok();
        }
        let addr = self.listen.parse::<SocketAddr>().ok()?;
        let ip = addr.ip();
        (!ip.is_loopback() && !ip.is_unspecified()).then(|| format!("http://{addr}"))
    }

    /// Токен Telegram-бота берётся только из env, указанного в конфиге.
    #[cfg_attr(not(feature = "telegram"), allow(dead_code))]
    pub fn telegram_bot_token(&self) -> Option<String> {
        token_from_env(&self.telegram_bot_token_env)
    }

    /// Токен RSS-Bridge — только из env `RSS_BRIDGE_TOKEN`.
    pub fn rss_bridge_token(&self) -> Option<String> {
        token_from_env(RSS_BRIDGE_TOKEN_ENV)
    }

    /// Токен station-hw - только из env `STATION_HW_TOKEN`.
    pub fn station_hw_token(&self) -> Option<String> {
        token_from_env(STATION_HW_TOKEN_ENV)
    }

    /// Тихие часы: явный `quiet_hours`, иначе legacy `weather_quiet_hours`.
    pub fn effective_quiet_hours(&self) -> Option<&str> {
        self.quiet_hours
            .as_deref()
            .or(self.weather_quiet_hours.as_deref())
    }

    /// Bearer-токен для фида: из env-имени `feed.bearer_token_env`, а для
    /// MtprotoRss без явного env-имени - fallback на env `TG_RSS_TOKEN`.
    pub fn feed_bearer_token(&self, feed: &FeedConfig) -> Option<String> {
        if let Some(env_name) = feed
            .bearer_token_env
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return token_from_env(env_name);
        }
        if feed.kind == FeedKind::MtprotoRss {
            return token_from_env(TG_RSS_TOKEN_ENV);
        }
        None
    }

    /// Решает, какие URL station-hw целевые для запроса.
    ///
    /// `requested` - алиас из пути, query или аргументов инструмента:
    /// - `Some("all")` (регистронезависимо) - все настроенные станции;
    /// - `Some(alias)` - URL одной станции из `station_hw_urls`;
    /// - `None` или пустая строка - legacy `station_hw_url`, а если его нет,
    ///   то все станции из `station_hw_urls`.
    pub fn resolve_station_hw_targets(
        &self,
        requested: Option<&str>,
    ) -> Result<Vec<String>, String> {
        if let Some(raw) = requested.map(str::trim).filter(|s| !s.is_empty()) {
            let alias = raw.to_lowercase();
            if matches!(alias.as_str(), "all" | "все" | "обе") {
                let targets =
                    collect_station_targets(&self.station_hw_urls, self.station_hw_url.as_deref());
                if targets.is_empty() {
                    return Err("no station_hw_url configured".into());
                }
                return Ok(targets);
            }
            let found = self
                .station_hw_urls
                .iter()
                .find(|(key, _)| key.trim().to_lowercase() == alias);
            if let Some((_, url)) = found {
                let url = url.trim().trim_end_matches('/');
                if url.is_empty() {
                    return Err(format!("unknown station alias: {alias}"));
                }
                return Ok(vec![url.to_string()]);
            }
            return Err(format!("unknown station alias: {alias}"));
        }
        // Без алиаса: legacy-одиночная станция или все станции из map.
        if let Some(url) = self
            .station_hw_url
            .as_deref()
            .map(str::trim)
            .filter(|u| !u.is_empty())
        {
            return Ok(vec![url.trim_end_matches('/').to_string()]);
        }
        let targets = collect_station_targets(&self.station_hw_urls, None);
        if targets.is_empty() {
            return Err("station_hw_url not configured".into());
        }
        Ok(targets)
    }

    /// Все настроенные URL station-hw без дублей: сначала `station_hw_urls`
    /// (в порядке ключей), затем legacy `station_hw_url`. Хвостовые слеши
    /// срезаны, пустые значения отброшены.
    pub fn broadcast_station_hw_targets(&self) -> Vec<String> {
        collect_station_targets(&self.station_hw_urls, self.station_hw_url.as_deref())
    }

    pub fn weather_targets(&self) -> Vec<String> {
        if !self.weather_station_urls.is_empty() {
            return self.weather_station_urls.clone();
        }
        self.broadcast_station_hw_targets()
    }
}

/// Собирает непустые URL station-hw без дублей: сначала значения map (в порядке
/// ключей BTreeMap), затем одиночный legacy URL. Хвостовые слеши срезаны.
fn collect_station_targets(map: &BTreeMap<String, String>, single: Option<&str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for url in map.values() {
        let trimmed = url.trim().trim_end_matches('/');
        if !trimmed.is_empty() && !out.iter().any(|e| e == trimmed) {
            out.push(trimmed.to_string());
        }
    }
    if let Some(single) = single.map(str::trim) {
        let trimmed = single.trim_end_matches('/');
        if !trimmed.is_empty() && !out.iter().any(|e| e == trimmed) {
            out.push(trimmed.to_string());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn radio_relay_base_url_resolution() {
        let parse = |raw: &str| CompanionConfig::from_toml(raw).unwrap();
        let defaults = parse("");
        assert!(defaults.radio.relay);
        assert!(defaults.radio.stream_base_url.is_none());

        for (listen, want) in [
            ("127.0.0.1:18105", None),
            ("0.0.0.0:18105", None),
            ("198.51.100.10:18105", Some("http://198.51.100.10:18105")),
            ("[2001:db8::10]:18105", Some("http://[2001:db8::10]:18105")),
        ] {
            let cfg = parse(&format!("listen = \"{listen}\"\n"));
            assert_eq!(cfg.effective_radio_stream_base_url().as_deref(), want);
        }

        let off =
            parse("[radio]\nrelay = false\nstream_base_url = \"http://198.51.100.20:18105\"\n");
        assert_eq!(off.effective_radio_stream_base_url(), None);

        let mut cfg = parse("[radio]\nstream_base_url = \"http://198.51.100.20:18105/\"\n");
        assert!(cfg.validate().is_ok());
        assert_eq!(
            cfg.effective_radio_stream_base_url().as_deref(),
            Some("http://198.51.100.20:18105")
        );

        let with_creds = format!("http://{}:{}@198.51.100.20", "u", "p");
        for bad in [
            "  ",
            "ftp://198.51.100.20",
            with_creds.as_str(),
            "http://198.51.100.20/?a=1",
            "http://198.51.100.20/#a",
        ] {
            cfg.radio.stream_base_url = Some(bad.to_string());
            assert!(cfg.validate().is_err(), "{bad}");
            assert_eq!(cfg.effective_radio_stream_base_url(), None, "{bad}");
        }
    }

    #[test]
    fn example_config_parses() {
        let raw = include_str!("../../../config/companion.example.toml");
        toml::from_str::<CompanionConfig>(raw).expect("example config must parse");
    }

    #[test]
    fn unknown_radio_key_is_rejected() {
        let raw = "[radio]\ndefault_station_profile = \"child\"\n";
        assert!(toml::from_str::<CompanionConfig>(raw).is_err());
    }

    #[test]
    fn defaults_use_loopback_listen() {
        let cfg = CompanionConfig::from_toml("").unwrap();
        assert_eq!(cfg.listen, "127.0.0.1:18105");
        assert_eq!(cfg.timezone, "UTC");
        assert_eq!(cfg.telegram_bot_token_env, "TELEGRAM_BOT_TOKEN");
        assert!(cfg.feeds.is_empty());
        assert!(cfg.contacts.is_empty());
    }

    #[test]
    fn station_hw_urls_defaults_to_empty_map() {
        let cfg = CompanionConfig::from_toml("").unwrap();
        assert!(cfg.station_hw_urls.is_empty());
    }

    #[test]
    fn legacy_single_url_backwards_compatible() {
        let cfg =
            CompanionConfig::from_toml("station_hw_url = \"http://192.0.2.10:8090/\"\n").unwrap();
        assert_eq!(
            cfg.station_hw_url.as_deref(),
            Some("http://192.0.2.10:8090/")
        );
        // Хвостовой слэш срезается, одиночный URL резолвится без алиаса.
        assert_eq!(
            cfg.resolve_station_hw_targets(None).unwrap(),
            vec!["http://192.0.2.10:8090".to_string()]
        );
        assert_eq!(
            cfg.resolve_station_hw_targets(Some("")).unwrap(),
            vec!["http://192.0.2.10:8090".to_string()]
        );
    }

    #[test]
    fn alias_lookup_is_case_insensitive() {
        let cfg = CompanionConfig::from_toml(
            "station_hw_urls = { kitchen = \"http://192.0.2.11:8090\", living = \"http://192.0.2.12:8090/\" }\n",
        )
        .unwrap();
        assert_eq!(
            cfg.resolve_station_hw_targets(Some("kitchen")).unwrap(),
            vec!["http://192.0.2.11:8090".to_string()]
        );
        assert_eq!(
            cfg.resolve_station_hw_targets(Some("  LiViNg ")).unwrap(),
            vec!["http://192.0.2.12:8090".to_string()]
        );
    }

    #[test]
    fn unknown_alias_returns_error() {
        let cfg = CompanionConfig::from_toml(
            "station_hw_urls = { kitchen = \"http://192.0.2.11:8090\" }\n",
        )
        .unwrap();
        assert_eq!(
            cfg.resolve_station_hw_targets(Some("bedroom")).unwrap_err(),
            "unknown station alias: bedroom"
        );
    }

    #[test]
    fn radio_defaults_and_custom_section_parse() {
        let cfg = CompanionConfig::from_toml("").unwrap();
        assert!(cfg.radio.search);
        assert!(cfg.radio.dir.is_none());
        assert!(cfg.radio.country.is_none());
        assert_eq!(cfg.radio.mirrors.len(), 3);
        assert!(cfg.default_language.is_none());

        let raw = concat!(
            "default_language = \"ru\"\n",
            "[radio]\n",
            "dir = \"/etc/station-companion/radio\"\n",
            "search = false\n",
            "country = \"RU\"\n",
            "mirrors = [\"https://de1.api.radio-browser.info\"]\n",
        );
        let cfg = CompanionConfig::from_toml(raw).unwrap();
        assert_eq!(cfg.default_language.as_deref(), Some("ru"));
        assert_eq!(
            cfg.radio.dir.as_deref(),
            Some("/etc/station-companion/radio")
        );
        assert!(!cfg.radio.search);
        assert_eq!(cfg.radio.country.as_deref(), Some("RU"));
        assert_eq!(cfg.radio.mirrors.len(), 1);
    }

    #[test]
    fn all_targets_dedup_map_first() {
        let cfg = CompanionConfig::from_toml(
            "station_hw_urls = { a = \"http://192.0.2.11:8090\", b = \"http://192.0.2.12:8090/\" }\nstation_hw_url = \"http://192.0.2.11:8090\"\n",
        )
        .unwrap();
        assert_eq!(
            cfg.resolve_station_hw_targets(Some("all")).unwrap(),
            vec![
                "http://192.0.2.11:8090".to_string(),
                "http://192.0.2.12:8090".to_string(),
            ]
        );
        // "ALL" регистронезависим.
        assert_eq!(
            cfg.resolve_station_hw_targets(Some("ALL")).unwrap().len(),
            2
        );
        // Пустой конфиг: "all" дает ошибку.
        let empty = CompanionConfig::from_toml("").unwrap();
        assert_eq!(
            empty.resolve_station_hw_targets(Some("all")).unwrap_err(),
            "no station_hw_url configured"
        );
    }

    #[test]
    fn broadcast_targets_dedup_across_map_and_single() {
        let cfg = CompanionConfig::from_toml(
            "station_hw_urls = { a = \"http://192.0.2.11:8090\", b = \"http://192.0.2.12:8090\" }\nstation_hw_url = \"http://192.0.2.12:8090/\"\n",
        )
        .unwrap();
        assert_eq!(
            cfg.broadcast_station_hw_targets(),
            vec![
                "http://192.0.2.11:8090".to_string(),
                "http://192.0.2.12:8090".to_string(),
            ]
        );
        // Ничего не настроено: пустой вектор.
        assert!(CompanionConfig::from_toml("")
            .unwrap()
            .broadcast_station_hw_targets()
            .is_empty());
    }

    #[test]
    fn weather_targets_falls_back_to_broadcast() {
        let cfg = CompanionConfig::from_toml(
            "station_hw_urls = { a = \"http://192.0.2.11:8090\" }\nstation_hw_url = \"http://192.0.2.12:8090\"\n",
        )
        .unwrap();
        assert_eq!(
            cfg.weather_targets(),
            vec![
                "http://192.0.2.11:8090".to_string(),
                "http://192.0.2.12:8090".to_string(),
            ]
        );
        // Явные weather_station_urls приоритетнее fallback.
        let cfg2 = CompanionConfig::from_toml(
            "weather_station_urls = [\"http://192.0.2.20:8090\"]\nstation_hw_url = \"http://192.0.2.21:8090\"\n",
        )
        .unwrap();
        assert_eq!(
            cfg2.weather_targets(),
            vec!["http://192.0.2.20:8090".to_string()]
        );
    }
}
