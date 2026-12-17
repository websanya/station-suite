//! Конфигурация station-companion-mcp (TOML).
//!
//! Секреты НИКОГДА не читаются из TOML: только из переменных окружения
//! (`RSS_BRIDGE_TOKEN`, `STATION_HW_TOKEN`, `COMPANION_MCP_TOKEN`, а также
//! env-имя из `telegram_bot_token_env`).

use std::path::Path;

use serde::Deserialize;

pub const RSS_BRIDGE_TOKEN_ENV: &str = "RSS_BRIDGE_TOKEN";
pub const STATION_HW_TOKEN_ENV: &str = "STATION_HW_TOKEN";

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

/// Источник фидов/лент companion-контура.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeedKind {
    Rss,
    TelegramBridge,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FeedConfig {
    pub name: String,
    #[serde(default)]
    pub rubric: String,
    pub target: String,
    pub kind: FeedKind,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(not(feature = "telegram"), allow(dead_code))]
pub struct ContactConfig {
    pub alias: String,
    pub display_name: String,
    pub telegram_chat_id: i64,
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
    #[allow(dead_code)]
    pub snapcast_rpc_url: Option<String>,
    pub station_hw_url: Option<String>,
    #[cfg_attr(not(feature = "telegram"), allow(dead_code))]
    pub telegram_proxy_url: Option<String>,

    #[serde(default = "default_telegram_bot_token_env")]
    #[cfg_attr(not(feature = "telegram"), allow(dead_code))]
    pub telegram_bot_token_env: String,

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
    /// European AQI threshold to display `A<val>` on the speaker clock (default 60).
    pub weather_aqi_threshold: Option<u32>,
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
        Self::from_toml(&raw).map_err(|e| format!("parse {}: {e}", path.display()))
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

    /// Токен station-hw — только из env `STATION_HW_TOKEN`.
    pub fn station_hw_token(&self) -> Option<String> {
        token_from_env(STATION_HW_TOKEN_ENV)
    }

    pub fn weather_targets(&self) -> Vec<String> {
        if !self.weather_station_urls.is_empty() {
            return self.weather_station_urls.clone();
        }
        self.station_hw_url.clone().into_iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_use_loopback_listen() {
        let cfg = CompanionConfig::from_toml("").unwrap();
        assert_eq!(cfg.listen, "127.0.0.1:18105");
        assert_eq!(cfg.timezone, "UTC");
        assert_eq!(cfg.telegram_bot_token_env, "TELEGRAM_BOT_TOKEN");
        assert!(cfg.feeds.is_empty());
        assert!(cfg.contacts.is_empty());
    }
}
