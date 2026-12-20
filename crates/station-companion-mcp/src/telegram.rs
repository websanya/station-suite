//! Telegram bridge for `station-companion-mcp`.
//!
//! Long-polls the Telegram Bot API, applies a fail-closed chat whitelist and
//! routes plain texts into the pager store, `/status` into a concise Russian
//! summary and `/remind +<N>m|h <title>` into staged reminders.
//!
//! Redaction rule: the bot token lives in the request URL, so EVERY reqwest
//! error is rendered through `e.without_url()` — the token must never reach
//! logs or error strings.

use std::sync::Arc;
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use serde::Deserialize;
use tracing::{info, warn};

use crate::config::{CompanionConfig, ContactConfig};
use crate::store::Store;
use station_protocol::{DeviceCommand, LedRequest, LedTarget, Priority, Rgb};
use station_telemetry::MetricsRegistry;

const TELEGRAM_API: &str = "https://api.telegram.org";
const MAX_PAGER_TEXT_CHARS: usize = 1_000;
const REMIND_MAX_TITLE_CHARS: usize = 200;
/// 7 days, expressed in minutes.
const REMIND_MAX_MINUTES: i64 = 10_080;
const REMIND_MAX_HOURS: i64 = 168;

/// Builds the shared `reqwest` client for Telegram calls.
///
/// `proxy_url` (e.g. `socks5h://127.0.0.1:1080`) is applied when `Some` and
/// non-empty; blank/whitespace values are treated as "no proxy".
pub fn build_telegram_client(proxy_url: Option<&str>) -> Result<reqwest::Client, String> {
    let builder = reqwest::Client::builder().timeout(Duration::from_secs(40));
    let builder = match proxy_url.map(str::trim).filter(|u| !u.is_empty()) {
        Some(url) => {
            let proxy =
                reqwest::Proxy::all(url).map_err(|_| "invalid telegram_proxy_url".to_string())?;
            builder.proxy(proxy)
        }
        None => builder.no_proxy(),
    };
    builder.build().map_err(|e| e.to_string())
}

/// Sends a plain message via `sendMessage`.
///
/// Checks BOTH the HTTP status and the Telegram JSON envelope (`"ok": true`).
/// All error paths go through `without_url()` so the token never leaks.
pub async fn send_message(
    client: &reqwest::Client,
    token: &str,
    chat_id: i64,
    text: &str,
) -> Result<(), String> {
    let url = format!("{TELEGRAM_API}/bot{token}/sendMessage");
    let resp = client
        .post(&url)
        .json(&serde_json::json!({ "chat_id": chat_id, "text": text }))
        .send()
        .await
        .map_err(|e| e.without_url().to_string())?;

    let status = resp.status();
    let body: serde_json::Value = resp.json().await.map_err(|e| e.without_url().to_string())?;

    let ok = body.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
    if status.is_success() && ok {
        return Ok(());
    }

    let description = body
        .get("description")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown telegram error");
    Err(format!(
        "telegram sendMessage failed: HTTP {status}: {description}"
    ))
}

/// Result of routing one incoming text message.
#[derive(Debug)]
#[allow(dead_code)]
pub enum BotAction {
    StoredPager { id: i64, reply: String },
    CreatedReminder { ids: Vec<i64>, reply: String },
    Status { reply: String },
    Ignored,
}

/// Fail-closed whitelist: only chats present in `contacts` ever get a reply.
pub fn handle_incoming_text(
    store: &Store,
    contacts: &[ContactConfig],
    chat_id: i64,
    text: &str,
) -> BotAction {
    // Fail-closed: strangers are silently ignored, never answered.
    let contact = match contacts.iter().find(|c| c.telegram_chat_id == chat_id) {
        Some(c) => c,
        None => return BotAction::Ignored,
    };

    let trimmed = text.trim();
    if trimmed.is_empty() {
        return BotAction::Ignored;
    }

    if trimmed == "/status" || trimmed.starts_with("/status ") {
        return BotAction::Status {
            reply: status_reply(store, &contact.alias),
        };
    }

    if trimmed.starts_with("/remind") {
        return match parse_remind(trimmed) {
            Some((minutes, title)) => {
                let Ok(event_at) = Timestamp::now().checked_add(SignedDuration::from_mins(minutes))
                else {
                    return BotAction::Status {
                        reply: "Некорректный интервал напоминания.".into(),
                    };
                };
                let when = event_at.strftime("%Y-%m-%dT%H:%M:%SZ").to_string();
                let ids = match store.add_reminder_stages(&title, &when, &[0]) {
                    Ok(v) => v,
                    Err(e) => {
                        warn!(error = %e, "add_reminder_stages failed");
                        return BotAction::Status {
                            reply: "Не удалось сохранить напоминание.".into(),
                        };
                    }
                };
                BotAction::CreatedReminder {
                    ids,
                    reply: format!("⏰ Напоминание «{title}» создано на {when}."),
                }
            }
            None => BotAction::Status {
                reply: "Формат: /remind +30m Текст или /remind +2h Текст".into(),
            },
        };
    }

    // Plain text -> pager, truncated safely on char boundaries.
    let truncated: String = trimmed.chars().take(MAX_PAGER_TEXT_CHARS).collect();
    let id = match store.add_pager_message(&contact.display_name, &contact.alias, &truncated) {
        Ok(id) => id,
        Err(e) => {
            warn!(error = %e, "add_pager_message failed");
            return BotAction::Status {
                reply: "Не удалось сохранить сообщение.".into(),
            };
        }
    };
    BotAction::StoredPager {
        id,
        reply: "Сообщение доставлено на станцию.".into(),
    }
}

fn status_reply(store: &Store, caller_alias: &str) -> String {
    const MAX_LINE_CHARS: usize = 160;
    const MAX_REPLY_CHARS: usize = 3900;

    let reminders = store.list_upcoming_reminders(5).unwrap_or_default();
    let unread: Vec<_> = store
        .unread_pager_messages(50)
        .unwrap_or_default()
        .into_iter()
        .filter(|m| m.recipient_alias == caller_alias)
        .collect();

    let mut lines = vec![format!(
        "Статус: напоминаний впереди: {}, ваших непрочитанных сообщений: {}",
        reminders.len(),
        unread.len()
    )];
    for r in reminders.iter().take(5) {
        let title: String = r.title.chars().take(MAX_LINE_CHARS).collect();
        lines.push(format!("• {} ({})", title, r.event_at_utc));
    }
    for m in unread.iter().take(10) {
        let snippet: String = m.text.chars().take(MAX_LINE_CHARS).collect();
        lines.push(format!("• {}: {}", m.sender_name, snippet));
    }
    let full = lines.join("\n");
    if full.chars().count() > MAX_REPLY_CHARS {
        let mut cut: String = full.chars().take(MAX_REPLY_CHARS).collect();
        cut.push('…');
        cut
    } else {
        full
    }
}

/// Parses `+<N>m <title>` / `+<N>h <title>` after the `/remind` prefix.
///
/// Bounds: N in `1..=10080` for minutes, `1..=168` for hours; title must be
/// non-empty and at most 200 chars (counted in Unicode chars).
fn parse_remind(text: &str) -> Option<(i64, String)> {
    let rest = text
        .strip_prefix("/remind")?
        .trim_start()
        .strip_prefix('+')?;
    let digit_end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    let (num, tail) = rest.split_at(digit_end);
    let n: i64 = num.parse().ok()?;

    let mut chars = tail.chars();
    let unit = chars.next()?;
    let title = chars.as_str().trim();

    let minutes = match unit {
        'm' if (1..=REMIND_MAX_MINUTES).contains(&n) => n,
        'h' if (1..=REMIND_MAX_HOURS).contains(&n) => n.checked_mul(60)?,
        _ => return None,
    };

    if title.is_empty() || title.chars().count() > REMIND_MAX_TITLE_CHARS {
        return None;
    }
    Some((minutes, title.to_string()))
}

// ---- Telegram long-polling wire types -------------------------------------

#[derive(Debug, Deserialize)]
struct TgUpdatesResponse {
    ok: bool,
    #[serde(default)]
    result: Vec<TgUpdate>,
}

#[derive(Debug, Deserialize)]
struct TgUpdate {
    update_id: i64,
    message: Option<TgMessage>,
}

#[derive(Debug, Deserialize)]
struct TgMessage {
    chat: TgChat,
    text: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TgChat {
    id: i64,
}

/// Soft cyan/blue pager pulse to every configured station-hw endpoint.
/// Best-effort: one unreachable station is logged redacted and does not
/// block the pulse to the other stations.
async fn fire_led_pulse(hw_client: &reqwest::Client, cfg: &CompanionConfig) {
    let targets = cfg.broadcast_station_hw_targets();
    if targets.is_empty() {
        return;
    }

    let command = DeviceCommand::Led(LedRequest {
        target: LedTarget::Ring,
        color: Rgb::new(0, 180, 255),
        priority: Priority::Pager,
        ttl_secs: 60,
        pulse: true,
    });

    let tok = cfg.station_hw_token();
    let mut set = tokio::task::JoinSet::new();
    for (idx, base_url) in targets.into_iter().enumerate() {
        let client = hw_client.clone();
        let tok = tok.clone();
        let cmd = command.clone();
        set.spawn(async move {
            let url = format!("{}/v1/command", base_url.trim_end_matches('/'));
            let mut req = client.post(&url).timeout(Duration::from_secs(4)).json(&cmd);
            if let Some(t) = tok.as_deref() {
                req = req.bearer_auth(t);
            }
            match req.send().await {
                Ok(r) if r.status().is_success() => {}
                Ok(r) => {
                    warn!(station_idx = idx, status = %r.status(), "pager LED pulse rejected by station hw")
                }
                Err(e) => {
                    warn!(station_idx = idx, error = %e.without_url(), "pager LED pulse failed")
                }
            }
        });
    }
    while set.join_next().await.is_some() {}
}

/// Long-polls `getUpdates` forever, dispatching whitelisted messages.
///
/// Network errors are logged redacted (`without_url`) and retried after 5s.
pub async fn run_polling_loop(
    tg_client: reqwest::Client,
    hw_client: reqwest::Client,
    cfg: CompanionConfig,
    store: Arc<Store>,
    metrics: Arc<MetricsRegistry>,
    token: String,
) {
    info!("telegram polling loop started");
    let url = format!("{TELEGRAM_API}/bot{token}/getUpdates");
    let mut offset: i64 = 0;

    loop {
        let offset_s = offset.to_string();
        let resp = tg_client
            .get(&url)
            .query(&[
                ("timeout", "25"),
                ("offset", offset_s.as_str()),
                ("allowed_updates", r#"["message"]"#),
            ])
            .send()
            .await;

        let resp = match resp {
            Ok(r) => r,
            Err(e) => {
                warn!(error = %e.without_url(), "telegram getUpdates failed");
                tokio::time::sleep(Duration::from_secs(5)).await;
                continue;
            }
        };

        let status = resp.status();
        let body = match resp.text().await {
            Ok(t) => t,
            Err(e) => {
                warn!(error = %e.without_url(), "telegram getUpdates body read failed");
                tokio::time::sleep(Duration::from_secs(5)).await;
                continue;
            }
        };

        let parsed: TgUpdatesResponse = match serde_json::from_str(&body) {
            Ok(p) => p,
            Err(e) => {
                warn!(error = %e, status = %status, "telegram getUpdates unparsable body");
                tokio::time::sleep(Duration::from_secs(5)).await;
                continue;
            }
        };

        if !status.is_success() || !parsed.ok {
            warn!(status = %status, "telegram getUpdates returned non-ok envelope");
            tokio::time::sleep(Duration::from_secs(5)).await;
            continue;
        }

        for update in parsed.result {
            offset = offset.max(update.update_id + 1);

            let Some(message) = update.message else {
                continue;
            };
            let Some(text) = message.text else { continue };
            let chat_id = message.chat.id;

            match handle_incoming_text(&store, &cfg.contacts, chat_id, &text) {
                BotAction::StoredPager { reply, .. } => {
                    metrics.increment_counter("pager_incoming_total", 1);
                    fire_led_pulse(&hw_client, &cfg).await;
                    if let Err(e) = send_message(&tg_client, &token, chat_id, &reply).await {
                        warn!(error = %e, chat_id, "pager reply send failed");
                    }
                }
                BotAction::CreatedReminder { reply, .. } | BotAction::Status { reply } => {
                    if let Err(e) = send_message(&tg_client, &token, chat_id, &reply).await {
                        warn!(error = %e, chat_id, "telegram reply send failed");
                    }
                }
                BotAction::Ignored => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> Store {
        Store::open_in_memory().expect("in-memory store")
    }

    fn contact(chat_id: i64) -> ContactConfig {
        ContactConfig {
            telegram_chat_id: chat_id,
            display_name: "Alice".into(),
            alias: "alice".into(),
        }
    }

    #[test]
    fn unknown_chat_id_is_ignored() {
        let store = store();
        let contacts = vec![contact(111)];

        // Stranger: never answered.
        assert!(matches!(
            handle_incoming_text(&store, &contacts, 222, "привет"),
            BotAction::Ignored
        ));
        // Empty text from an allowed chat: also ignored.
        assert!(matches!(
            handle_incoming_text(&store, &contacts, 111, "   \n "),
            BotAction::Ignored
        ));
    }

    #[test]
    fn plain_text_from_allowed_contact_stored_in_pager() {
        let store = store();
        let contacts = vec![contact(111)];

        match handle_incoming_text(&store, &contacts, 111, "Включи чайник") {
            BotAction::StoredPager { id, reply } => {
                assert!(id > 0);
                assert_eq!(reply, "Сообщение доставлено на станцию.");
            }
            other => panic!("expected StoredPager, got {other:?}"),
        }

        let unread = store.unread_pager_messages(10).unwrap();
        assert_eq!(unread.len(), 1);
        assert_eq!(unread[0].text, "Включи чайник");
    }

    #[test]
    fn remind_relative_minutes_and_hours_creates_reminder() {
        let store = store();
        let contacts = vec![contact(111)];

        match handle_incoming_text(&store, &contacts, 111, "/remind +30m Купить молоко")
        {
            BotAction::CreatedReminder { ids, reply } => {
                assert!(!ids.is_empty());
                assert!(reply.contains("Купить молоко"));
            }
            other => panic!("expected CreatedReminder, got {other:?}"),
        }

        match handle_incoming_text(&store, &contacts, 111, "/remind +2h Встреча") {
            BotAction::CreatedReminder { ids, .. } => assert!(!ids.is_empty()),
            other => panic!("expected CreatedReminder, got {other:?}"),
        }

        assert!(store.list_upcoming_reminders(10).unwrap().len() >= 2);
    }

    #[test]
    fn remind_invalid_syntax_returns_usage() {
        let store = store();
        let contacts = vec![contact(111)];
        let usage = "Формат: /remind +30m Текст или /remind +2h Текст";

        for text in [
            "/remind",
            "/remindabc",
            "/remind 30m Без плюса",
            "/remind +0m Ноль",
            "/remind +200h Слишком давно",
            "/remind +30m",          // пустой заголовок
            "/remind +5d Пять дней", // неподдерживаемая единица
        ] {
            match handle_incoming_text(&store, &contacts, 111, text) {
                BotAction::Status { reply } => assert_eq!(reply, usage),
                other => panic!("for {text:?}: expected usage Status, got {other:?}"),
            }
        }
    }

    #[test]
    fn build_telegram_client_accepts_socks5h_proxy() {
        let client =
            build_telegram_client(Some("socks5h://127.0.0.1:1080")).expect("socks5h proxy");
        // Blank proxy URLs fall back to a direct client.
        let direct = build_telegram_client(Some("   ")).expect("blank proxy ignored");
        assert!(build_telegram_client(None).is_ok());
        drop((client, direct));
    }
}
