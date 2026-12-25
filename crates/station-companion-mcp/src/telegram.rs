//! Telegram-бот компаньона: команды, inline-кнопки и пуш напоминаний.
//! Доступ только для chat_id из cfg.contacts (fail-closed).

use std::sync::Arc;
use std::time::Duration;

use jiff::{tz::Offset, SignedDuration, Timestamp};
use station_protocol::{DeviceCommand, LedRequest, LedTarget, Priority, Rgb};
use teloxide::adaptors::throttle::Limits;
use teloxide::adaptors::Throttle;
use teloxide::payloads::{EditMessageReplyMarkupSetters, GetUpdatesSetters, SendMessageSetters};
use teloxide::prelude::*;
use teloxide::types::{
    AllowedUpdate, InlineKeyboardButton, InlineKeyboardMarkup, MaybeInaccessibleMessage, MessageId,
    UpdateKind,
};
use tg_raw::{ButtonAppearance, ButtonPolicy, ButtonStyle, NoopObserver, StyledBot, TgRaw};
use tracing::warn;

use crate::config::{CompanionConfig, ContactConfig, StationProfile};
use crate::store::{Reminder, Store};
use crate::weather::{current_local_minutes, is_in_quiet_hours, tz_offset_secs};

pub type CompanionBot = Throttle<StyledBot>;

const ACK_PATH: &str = "/v1/ack";
const COMMAND_PATH: &str = "/v1/command";
const HELP: &str = "Команды: /status, /profile, /remind +30m <текст>, \
    /remind 14:30 <текст>, /ack <id|all>. Обычный текст уходит на пейджер.";

pub struct CompanionButtonPolicy;

fn style_for(data: &str) -> Option<ButtonStyle> {
    if data.starts_with("ack:") {
        Some(ButtonStyle::Success)
    } else if data.starts_with("snz:") || data.starts_with("prf_cur:") {
        Some(ButtonStyle::Primary)
    } else {
        None
    }
}

impl ButtonPolicy for CompanionButtonPolicy {
    fn button_appearance(&self, button: &serde_json::Value, _is_group: bool) -> ButtonAppearance {
        let data = button
            .get("callback_data")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        ButtonAppearance::default().with_style(style_for(data))
    }
}

pub fn build_companion_bot(token: &str, proxy_url: Option<&str>) -> Result<CompanionBot, String> {
    let token = token.to_owned();
    let http = tg_raw::build_telegram_http_client(proxy_url).map_err(|e| e.to_string())?;
    let inner = teloxide::Bot::with_client(token.clone(), http.clone());
    let raw = TgRaw::new(
        http,
        "https://api.telegram.org",
        token,
        Arc::new(NoopObserver),
    );
    let styled = StyledBot::new(inner, raw, Arc::new(CompanionButtonPolicy));
    Ok(styled.throttle(Limits::default()))
}

struct Ctx {
    bot: CompanionBot,
    hw: reqwest::Client,
    cfg: CompanionConfig,
    store: Arc<Store>,
    metrics: Arc<station_telemetry::MetricsRegistry>,
}

pub async fn run_polling_loop(
    bot: CompanionBot,
    hw_client: reqwest::Client,
    cfg: CompanionConfig,
    store: Arc<Store>,
    metrics: Arc<station_telemetry::MetricsRegistry>,
) {
    let ctx = Ctx {
        bot,
        hw: hw_client,
        cfg,
        store,
        metrics,
    };
    let mut offset: i64 = 0;
    loop {
        let result = ctx
            .bot
            .get_updates()
            .offset(i32::try_from(offset).unwrap_or(i32::MAX))
            .timeout(25)
            .allowed_updates(vec![AllowedUpdate::Message, AllowedUpdate::CallbackQuery])
            .await;
        let updates = match result {
            Ok(updates) => updates,
            Err(_) => {
                // Текст ошибки не пишем: в URL запроса есть токен.
                warn!("telegram get_updates failed, retry in 5s");
                tokio::time::sleep(Duration::from_secs(5)).await;
                continue;
            }
        };
        for update in updates {
            offset = offset.max(i64::from(update.id.0) + 1);
            match update.kind {
                UpdateKind::Message(msg) => handle_message(&ctx, &msg).await,
                UpdateKind::CallbackQuery(q) => handle_callback(&ctx, q).await,
                _ => {}
            }
        }
    }
}

fn allowed_id(allowed: impl IntoIterator<Item = i64>, id: Option<i64>) -> bool {
    id.is_some_and(|id| allowed.into_iter().any(|a| a == id))
}

fn find_contact(cfg: &CompanionConfig, chat_id: i64) -> Option<&ContactConfig> {
    cfg.contacts.iter().find(|c| c.telegram_chat_id == chat_id)
}

async fn reply(ctx: &Ctx, chat: ChatId, text: impl Into<String>, kb: Option<InlineKeyboardMarkup>) {
    let mut req = ctx.bot.send_message(chat, text.into());
    if let Some(kb) = kb {
        req = req.reply_markup(kb);
    }
    if req.await.is_err() {
        warn!("telegram send_message failed");
    }
}

async fn handle_message(ctx: &Ctx, msg: &Message) {
    let Some(contact) = find_contact(&ctx.cfg, msg.chat.id.0) else {
        return;
    };
    let Some(text) = msg.text().map(str::trim).filter(|t| !t.is_empty()) else {
        return;
    };
    let chat = msg.chat.id;
    let (head, args) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    let command = head.split('@').next().unwrap_or(head);
    let args = args.trim();
    match command {
        "/status" => {
            let body = status_text(ctx, &contact.alias);
            reply(ctx, chat, body, profile_keyboard(ctx)).await;
        }
        "/profile" => cmd_profile(ctx, chat, args).await,
        "/remind" => cmd_remind(ctx, chat, args).await,
        "/ack" => cmd_ack(ctx, chat, args).await,
        c if c.starts_with('/') => reply(ctx, chat, HELP, None).await,
        _ => cmd_pager(ctx, chat, &contact.display_name, &contact.alias, text).await,
    }
}

fn station_profile(ctx: &Ctx, alias: &str) -> StationProfile {
    let default = ctx.cfg.default_station_profile;
    match ctx.store.get_station_profile(alias, default) {
        Ok(profile) => profile,
        Err(e) => {
            warn!(error = %e, "get_station_profile failed");
            // При сбое БД считаем станцию детской: лучше не мигать.
            StationProfile::Child
        }
    }
}

fn profile_keyboard(ctx: &Ctx) -> Option<InlineKeyboardMarkup> {
    let list: Vec<(String, bool)> = ctx
        .cfg
        .station_hw_urls
        .keys()
        .map(|a| {
            (
                a.clone(),
                matches!(station_profile(ctx, a), StationProfile::Adult),
            )
        })
        .collect();
    (!list.is_empty()).then(|| build_profile_keyboard(&list))
}

/// Пара (имя станции, взрослый профиль) дает один ряд из двух кнопок.
fn build_profile_keyboard(stations: &[(String, bool)]) -> InlineKeyboardMarkup {
    InlineKeyboardMarkup::new(stations.iter().map(|(alias, adult)| {
        [("adult", "взрослый", *adult), ("child", "детский", !*adult)].map(|(mode, label, on)| {
            let prefix = if on { "prf_cur" } else { "prf" };
            InlineKeyboardButton::callback(
                format!("{alias}: {label}"),
                format!("{prefix}:{alias}:{mode}"),
            )
        })
    }))
}

fn status_text(ctx: &Ctx, caller: &str) -> String {
    let mut out = String::from("Напоминания:\n");
    match ctx
        .store
        .list_active_and_upcoming_reminders(10, None, false)
    {
        Ok(list) if list.is_empty() => out.push_str("нет\n"),
        Ok(list) => {
            for r in list {
                out.push_str(&format!(
                    "#{} [{}] {} {}\n",
                    r.id, r.status, r.remind_at_utc, r.title
                ));
            }
        }
        Err(e) => {
            warn!(error = %e, "list reminders failed");
            out.push_str("ошибка чтения\n");
        }
    }
    out.push_str("\nПейджер:\n");
    match ctx.store.unread_pager_messages(20) {
        Ok(list) => {
            let mine: Vec<_> = list
                .into_iter()
                .filter(|m| m.recipient_alias == caller)
                .collect();
            if mine.is_empty() {
                out.push_str("новых нет\n");
            } else {
                for m in mine {
                    out.push_str(&format!("- {}: {}\n", m.sender_name, m.text));
                }
            }
        }
        Err(e) => {
            warn!(error = %e, "read pager failed");
            out.push_str("ошибка чтения\n");
        }
    }
    out.push_str("\nПрофили станций:\n");
    for alias in ctx.cfg.station_hw_urls.keys() {
        let adult = matches!(station_profile(ctx, alias), StationProfile::Adult);
        let name = if adult {
            "взрослый"
        } else {
            "детский"
        };
        out.push_str(&format!("{alias}: {name}\n"));
    }
    out
}

fn parse_mode(mode: &str) -> Option<StationProfile> {
    match mode {
        "adult" => Some(StationProfile::Adult),
        "child" => Some(StationProfile::Child),
        _ => None,
    }
}

fn save_profile(ctx: &Ctx, alias: &str, mode: &str) -> Result<(), &'static str> {
    let trimmed = alias.trim();
    let canonical = ctx
        .cfg
        .station_hw_urls
        .keys()
        .find(|k| k.trim().eq_ignore_ascii_case(trimmed))
        .ok_or("Нет такой станции")?;
    let norm_mode = mode.trim().to_ascii_lowercase();
    let profile = parse_mode(&norm_mode).ok_or("Профиль: adult или child")?;
    let norm_alias = canonical.trim().to_lowercase();
    ctx.store
        .set_station_profile(&norm_alias, profile)
        .map_err(|e| {
            warn!(error = %e, "set_station_profile failed");
            "Не удалось сохранить профиль"
        })
}

async fn cmd_profile(ctx: &Ctx, chat: ChatId, args: &str) {
    let parts: Vec<&str> = args.split_whitespace().collect();
    let text = match parts.as_slice() {
        [] => "Станции:",
        [alias, mode] => save_profile(ctx, alias, mode)
            .err()
            .unwrap_or("Профиль сохранен"),
        _ => "Формат: /profile <station> <adult|child>",
    };
    reply(ctx, chat, text, profile_keyboard(ctx)).await;
}

fn local_offset(tz: &str) -> Offset {
    Offset::from_seconds(tz_offset_secs(tz)).unwrap_or(Offset::UTC)
}

fn parse_remind(args: &str, now: Timestamp, offset: Offset) -> Option<(Timestamp, String)> {
    let (when, title) = args.trim().split_once(char::is_whitespace)?;
    let title = title.trim();
    if title.is_empty() {
        return None;
    }
    let at = if let Some(rel) = when.strip_prefix('+') {
        let (num, unit) = match rel.strip_suffix('m') {
            Some(n) => (n, 60),
            None => (rel.strip_suffix('h')?, 3600),
        };
        let secs = num
            .parse::<u32>()
            .ok()
            .filter(|n| (1..=10_000).contains(n))?;
        now.checked_add(SignedDuration::from_secs(i64::from(secs) * unit))
            .ok()?
    } else {
        let (h, m) = when.split_once(':')?;
        let h: i8 = h.parse().ok().filter(|h| (0..24).contains(h))?;
        let m: i8 = m.parse().ok().filter(|m| (0..60).contains(m))?;
        let today = offset.to_datetime(now).date().at(h, m, 0, 0);
        let at = offset.to_timestamp(today).ok()?;
        if at > now {
            at
        } else {
            at.checked_add(SignedDuration::from_hours(24)).ok()?
        }
    };
    Some((at, title.to_owned()))
}

async fn cmd_remind(ctx: &Ctx, chat: ChatId, args: &str) {
    let offset = local_offset(&ctx.cfg.timezone);
    let Some((at, title)) = parse_remind(args, Timestamp::now(), offset) else {
        reply(ctx, chat, "Формат: /remind +30m|+2h|14:30 <текст>", None).await;
        return;
    };
    let when = at.strftime("%Y-%m-%dT%H:%M:%SZ").to_string();
    let text = match ctx.store.add_reminder_stages(&title, &when, &[0]) {
        Ok(_) => {
            let local = offset.to_datetime(at);
            format!(
                "Напомню {} в {:02}:{:02}: {title}",
                local.date(),
                local.hour(),
                local.minute()
            )
        }
        Err(e) => {
            warn!(error = %e, "add reminder failed");
            "Не удалось создать напоминание".to_owned()
        }
    };
    reply(ctx, chat, text, None).await;
}

async fn hw_post(ctx: &Ctx, base: &str, path: &str, body: &serde_json::Value) -> bool {
    let url = format!("{}{path}", base.trim_end_matches('/'));
    let mut req = ctx.hw.post(url).timeout(Duration::from_secs(5)).json(body);
    if let Some(token) = ctx.cfg.station_hw_token() {
        req = req.bearer_auth(token);
    }
    match req
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
    {
        Ok(_) => true,
        Err(e) => {
            warn!(error = %e.without_url(), path, "station-hw request failed");
            false
        }
    }
}

async fn broadcast(ctx: &Ctx, path: &str, body: serde_json::Value) {
    for base in ctx.cfg.broadcast_station_hw_targets() {
        hw_post(ctx, &base, path, &body).await;
    }
}

async fn clear_reminder_ring(ctx: &Ctx) {
    let body = serde_json::to_value(DeviceCommand::ClearPriority(Priority::Reminder))
        .expect("ClearPriority serializes");
    broadcast(ctx, COMMAND_PATH, body).await;
}

async fn fire_led_pulse(ctx: &Ctx) {
    if let Some(window) = ctx.cfg.effective_quiet_hours() {
        if is_in_quiet_hours(window, current_local_minutes(&ctx.cfg.timezone)) {
            return;
        }
    }
    let urls = &ctx.cfg.station_hw_urls;
    let targets: Vec<&String> = if urls.is_empty() {
        let adult = matches!(ctx.cfg.default_station_profile, StationProfile::Adult);
        ctx.cfg.station_hw_url.iter().filter(|_| adult).collect()
    } else {
        urls.iter()
            .filter(|(a, _)| matches!(station_profile(ctx, a), StationProfile::Adult))
            .map(|(_, url)| url)
            .collect()
    };
    let body = serde_json::to_value(DeviceCommand::Led(LedRequest {
        target: LedTarget::Ring,
        color: Rgb::new(0, 180, 255),
        priority: Priority::Pager,
        ttl_secs: 60,
        pulse: true,
    }))
    .expect("LedRequest serializes");
    for base in targets {
        hw_post(ctx, base, COMMAND_PATH, &body).await;
    }
}

async fn cmd_pager(ctx: &Ctx, chat: ChatId, from: &str, alias: &str, text: &str) {
    if let Err(e) = ctx.store.add_pager_message(from, alias, text) {
        warn!(error = %e, "add pager message failed");
        reply(ctx, chat, "Не удалось сохранить сообщение", None).await;
        return;
    }
    ctx.metrics.increment_counter("pager_incoming_total", 1);
    fire_led_pulse(ctx).await;
    reply(ctx, chat, "Сообщение на пейджере", None).await;
}

async fn cmd_ack(ctx: &Ctx, chat: ChatId, args: &str) {
    let done = if args == "all" {
        ctx.store
            .ack_all_fired_for_station(None, false)
            .map(|n| n > 0)
            .map_err(|e| e.to_string())
    } else if let Ok(id) = args.parse() {
        ctx.store
            .ack_reminder_scoped(id, None, false)
            .map_err(|e| e.to_string())
    } else {
        reply(ctx, chat, "Формат: /ack <id|all>", None).await;
        return;
    };
    let text = match done {
        Ok(true) => {
            broadcast(ctx, ACK_PATH, serde_json::json!({ "id": args })).await;
            "Подтверждено"
        }
        Ok(false) => "Уже закрыто или не найдено",
        Err(e) => {
            warn!(error = %e, "ack failed");
            "Не удалось подтвердить"
        }
    };
    reply(ctx, chat, text, None).await;
}

async fn handle_callback(ctx: &Ctx, q: CallbackQuery) {
    let message = q.message.as_ref();
    let chat_id = message
        .map(|m| m.chat().id.0)
        .or_else(|| i64::try_from(q.from.id.0).ok());
    if !allowed_id(ctx.cfg.contacts.iter().map(|c| c.telegram_chat_id), chat_id) {
        return;
    }
    let data = q.data.as_deref().unwrap_or("");
    let (kind, rest) = data.split_once(':').unwrap_or((data, ""));
    let answer = match kind {
        "ack" => on_reminder_button(ctx, message, rest, false).await,
        "snz" => on_reminder_button(ctx, message, rest, true).await,
        "prf" => on_profile_button(ctx, message, rest).await,
        "prf_cur" => "Уже выбран",
        _ => "Неизвестная кнопка",
    };
    if ctx
        .bot
        .answer_callback_query(q.id.clone())
        .text(answer)
        .await
        .is_err()
    {
        warn!("answer_callback_query failed");
    }
}

async fn on_reminder_button(
    ctx: &Ctx,
    message: Option<&MaybeInaccessibleMessage>,
    raw_id: &str,
    snooze: bool,
) -> &'static str {
    let Ok(id) = raw_id.parse() else {
        return "Неверный id";
    };
    let (done, label) = if snooze {
        let Ok(at) = Timestamp::now().checked_add(SignedDuration::from_mins(15)) else {
            return "Ошибка времени";
        };
        let when = at.strftime("%Y-%m-%dT%H:%M:%SZ").to_string();
        let res = ctx.store.snooze_reminder(id, &when);
        (res.map_err(|e| e.to_string()), "Отложено на 15 минут")
    } else {
        let res = ctx.store.ack_reminder_scoped(id, None, false);
        (res.map_err(|e| e.to_string()), "Подтверждено")
    };
    match done {
        Ok(true) => {}
        Ok(false) => return "Уже закрыто или не найдено",
        Err(e) => {
            warn!(error = %e, "reminder button failed");
            return "Не удалось выполнить";
        }
    }
    clear_reminder_ring(ctx).await;
    if let Some(m) = message {
        let (chat, mid): (ChatId, MessageId) = (m.chat().id, m.id());
        let text = format!("Напоминание #{raw_id}: {label}");
        if ctx.bot.edit_message_text(chat, mid, text).await.is_err() {
            warn!("edit_message_text failed");
        }
    }
    label
}

async fn on_profile_button(
    ctx: &Ctx,
    message: Option<&MaybeInaccessibleMessage>,
    rest: &str,
) -> &'static str {
    let Some((alias, mode)) = rest.rsplit_once(':') else {
        return "Неверные данные";
    };
    if let Err(reason) = save_profile(ctx, alias, mode) {
        return reason;
    }
    if let (Some(m), Some(kb)) = (message, profile_keyboard(ctx)) {
        let req = ctx
            .bot
            .edit_message_reply_markup(m.chat().id, m.id())
            .reply_markup(kb);
        if req.await.is_err() {
            warn!("edit_message_reply_markup failed");
        }
    }
    "Профиль сохранен"
}

pub async fn send_message(bot: &CompanionBot, chat_id: i64, text: &str) -> Result<(), String> {
    bot.send_message(ChatId(chat_id), text)
        .await
        .map(drop)
        .map_err(|_| "telegram send_message failed".to_owned())
}

pub async fn push_due_reminder(
    bot: &CompanionBot,
    cfg: &CompanionConfig,
    reminder: &Reminder,
) -> bool {
    let keyboard = InlineKeyboardMarkup::new([[
        InlineKeyboardButton::callback("Подтвердить", format!("ack:{}", reminder.id)),
        InlineKeyboardButton::callback("Отложить +15м", format!("snz:{}", reminder.id)),
    ]]);
    let mut delivered = false;
    for contact in &cfg.contacts {
        let sent = bot
            .send_message(
                ChatId(contact.telegram_chat_id),
                format!("Напоминание: {}", reminder.title),
            )
            .reply_markup(keyboard.clone())
            .await;
        if sent.is_ok() {
            delivered = true;
        } else {
            warn!(alias = %contact.alias, "push reminder failed");
        }
    }
    delivered
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> Timestamp {
        "2026-12-24T12:00:00Z".parse().expect("valid timestamp")
    }

    fn at(args: &str) -> Option<String> {
        parse_remind(args, now(), Offset::UTC).map(|(t, _)| t.to_string())
    }

    #[test]
    fn parses_remind() {
        assert_eq!(at("+30m чай").as_deref(), Some("2026-12-24T12:30:00Z"));
        assert_eq!(at("+2h чай").as_deref(), Some("2026-12-24T14:00:00Z"));
        assert_eq!(at("14:30 чай").as_deref(), Some("2026-12-24T14:30:00Z"));
        assert_eq!(at("11:00 чай").as_deref(), Some("2026-12-25T11:00:00Z"));
        for bad in [
            "", "+30m", "+0m x", "+5d x", "+m x", "25:00 x", "12:60 x", "чай",
        ] {
            assert!(at(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn whitelist_is_fail_closed() {
        assert!(allowed_id([1, 2], Some(2)));
        assert!(!allowed_id([1, 2], Some(3)));
        assert!(!allowed_id([1, 2], None));
        assert!(!allowed_id([], Some(1)));
    }

    #[test]
    fn button_styles() {
        assert!(matches!(style_for("ack:1"), Some(ButtonStyle::Success)));
        assert!(matches!(style_for("snz:1"), Some(ButtonStyle::Primary)));
        assert!(matches!(
            style_for("prf_cur:a:adult"),
            Some(ButtonStyle::Primary)
        ));
        assert!(style_for("prf:a:child").is_none());
    }

    #[test]
    fn profile_keyboard_marks_current() {
        let kb = build_profile_keyboard(&[("kitchen".to_owned(), true)]);
        let json = serde_json::to_string(&kb).expect("serializable");
        assert!(json.contains("prf_cur:kitchen:adult"));
        assert!(json.contains("prf:kitchen:child"));
    }
}
