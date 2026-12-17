//! SQLite-хранилище companion-контура: многоступенчатые напоминания
//! и pager-сообщения (входящие/прочитанные). Bundled SQLite, без внешних зависимостей.
//!
//! Все времена хранятся в ЕДИНОМ виде UTC: `to_rfc3339_opts(SecondsFormat::Secs, true)`
//! (суффикс 'Z'), поэтому лексикографическое сравнение строк в SQLite корректно.

use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use chrono::{DateTime, SecondsFormat, Utc};
use rusqlite::{params, Connection, Row};
use serde::{Deserialize, Serialize};

/// Максимум ступеней напоминания и максимальный lead в минутах (365 дней).
const MAX_STAGES: usize = 10;
const MAX_LEAD_MINUTES: i64 = 525_600;

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS reminders (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    title         TEXT NOT NULL,
    event_at_utc  TEXT NOT NULL,
    remind_at_utc TEXT NOT NULL,
    status        TEXT NOT NULL DEFAULT 'scheduled',
    created_at    TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_reminders_due
    ON reminders (status, remind_at_utc);

CREATE TABLE IF NOT EXISTS pager_messages (
    id               INTEGER PRIMARY KEY AUTOINCREMENT,
    sender_name      TEXT NOT NULL,
    recipient_alias  TEXT NOT NULL,
    text             TEXT NOT NULL,
    status           TEXT NOT NULL DEFAULT 'unread',
    created_at       TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_pager_unread
    ON pager_messages (status, id);
"#;

#[derive(Debug)]
pub enum StoreError {
    Sql(rusqlite::Error),
    BadTime(String),
    BadInput(String),
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StoreError::Sql(e) => write!(f, "sqlite: {e}"),
            StoreError::BadTime(s) => write!(f, "invalid RFC3339 time: {s}"),
            StoreError::BadInput(s) => write!(f, "invalid input: {s}"),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<rusqlite::Error> for StoreError {
    fn from(e: rusqlite::Error) -> Self {
        StoreError::Sql(e)
    }
}

pub type Result<T> = std::result::Result<T, StoreError>;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Reminder {
    pub id: i64,
    pub title: String,
    pub event_at_utc: String,
    pub remind_at_utc: String,
    pub status: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PagerMessage {
    pub id: i64,
    pub sender_name: String,
    pub recipient_alias: String,
    pub text: String,
    pub status: String,
    pub created_at: String,
}

fn row_to_reminder(r: &Row) -> rusqlite::Result<Reminder> {
    Ok(Reminder {
        id: r.get(0)?,
        title: r.get(1)?,
        event_at_utc: r.get(2)?,
        remind_at_utc: r.get(3)?,
        status: r.get(4)?,
        created_at: r.get(5)?,
    })
}

fn row_to_pager(r: &Row) -> rusqlite::Result<PagerMessage> {
    Ok(PagerMessage {
        id: r.get(0)?,
        sender_name: r.get(1)?,
        recipient_alias: r.get(2)?,
        text: r.get(3)?,
        status: r.get(4)?,
        created_at: r.get(5)?,
    })
}

/// Единый формат времени: UTC, сек precision, суффикс 'Z'.
fn fmt_utc(dt: &DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn now_utc() -> String {
    fmt_utc(&Utc::now())
}

pub struct Store {
    conn: Mutex<Connection>,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        Self::new(Connection::open(path)?)
    }

    #[cfg(test)]
    pub fn open_in_memory() -> Result<Self> {
        Self::new(Connection::open_in_memory()?)
    }

    fn new(conn: Connection) -> Result<Self> {
        conn.execute_batch(SCHEMA)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn conn(&self) -> MutexGuard<'_, Connection> {
        self.conn
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Создаёт многоступенчатое напоминание: одна запись на каждый lead в минутах
    /// до события. Возвращает id строк в порядке lead_minutes.
    ///
    /// Fix #3: любое входное смещение (например `+05:00`) конвертируется в UTC,
    /// и `event_at_utc` / `remind_at_utc` сохраняются в uniform-формате 'Z'.
    /// Fix #4: валидация lead_minutes (<= 10 ступеней, 0..=525_600 минут,
    /// checked_sub_signed вместо паники).
    pub fn add_reminder_stages(
        &self,
        title: &str,
        event_at_utc: &str,
        lead_minutes: &[i64],
    ) -> Result<Vec<i64>> {
        if lead_minutes.len() > MAX_STAGES {
            return Err(StoreError::BadInput(format!(
                "too many reminder stages: max {MAX_STAGES}, got {}",
                lead_minutes.len()
            )));
        }
        for lead in lead_minutes {
            if !(0..=MAX_LEAD_MINUTES).contains(lead) {
                return Err(StoreError::BadInput(format!(
                    "lead_minutes {lead} out of range 0..={MAX_LEAD_MINUTES}"
                )));
            }
        }

        let event = DateTime::parse_from_rfc3339(event_at_utc)
            .map_err(|_| StoreError::BadTime(event_at_utc.to_string()))?
            .with_timezone(&Utc);
        let event_str = fmt_utc(&event);

        let now = now_utc();
        let conn = self.conn();
        let mut ids = Vec::with_capacity(lead_minutes.len());
        for lead in lead_minutes {
            let remind_at = fmt_utc(
                &event
                    .checked_sub_signed(chrono::Duration::minutes(*lead))
                    .ok_or_else(|| {
                        StoreError::BadInput(format!("lead_minutes {lead} overflows datetime"))
                    })?,
            );
            conn.execute(
                "INSERT INTO reminders (title, event_at_utc, remind_at_utc, status, created_at)
                 VALUES (?1, ?2, ?3, 'scheduled', ?4)",
                params![title, event_str, remind_at, now],
            )?;
            ids.push(conn.last_insert_rowid());
        }
        Ok(ids)
    }

    pub fn list_upcoming_reminders(&self, limit: i64) -> Result<Vec<Reminder>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT id, title, event_at_utc, remind_at_utc, status, created_at
             FROM reminders
             WHERE status = 'scheduled'
             ORDER BY remind_at_utc ASC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit], row_to_reminder)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    /// Напоминания со статусом 'scheduled', у которых remind_at_utc <= now.
    /// Все времени хранятся в uniform UTC-формате ('Z'), поэтому строковое
    /// сравнение в SQLite корректно — передавайте now в том же формате
    /// (`Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true)`).
    pub fn due_reminders(&self, now_utc: &str) -> Result<Vec<Reminder>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT id, title, event_at_utc, remind_at_utc, status, created_at
             FROM reminders
             WHERE status = 'scheduled' AND remind_at_utc <= ?1
             ORDER BY remind_at_utc ASC",
        )?;
        let rows = stmt.query_map(params![now_utc], row_to_reminder)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    pub fn mark_reminder_fired(&self, id: i64) -> Result<()> {
        self.conn().execute(
            "UPDATE reminders SET status = 'fired' WHERE id = ?1",
            params![id],
        )?;
        Ok(())
    }

    pub fn ack_reminder(&self, id: i64) -> Result<()> {
        self.conn().execute(
            "UPDATE reminders SET status = 'acked' WHERE id = ?1",
            params![id],
        )?;
        Ok(())
    }

    #[cfg_attr(not(feature = "telegram"), allow(dead_code))]
    pub fn add_pager_message(
        &self,
        sender_name: &str,
        recipient_alias: &str,
        text: &str,
    ) -> Result<i64> {
        let conn = self.conn();
        conn.execute(
            "INSERT INTO pager_messages (sender_name, recipient_alias, text, status, created_at)
             VALUES (?1, ?2, ?3, 'unread', ?4)",
            params![sender_name, recipient_alias, text, now_utc()],
        )?;
        Ok(conn.last_insert_rowid())
    }

    pub fn unread_pager_messages(&self, limit: i64) -> Result<Vec<PagerMessage>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT id, sender_name, recipient_alias, text, status, created_at
             FROM pager_messages
             WHERE status = 'unread'
             ORDER BY id ASC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit], row_to_pager)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    pub fn mark_pager_read(&self, id: i64) -> Result<()> {
        self.conn().execute(
            "UPDATE pager_messages SET status = 'read' WHERE id = ?1",
            params![id],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multi_stage_reminder_creates_all_stages() {
        let store = Store::open_in_memory().unwrap();
        let ids = store
            .add_reminder_stages("Приём врача", "2026-12-18T10:00:00+00:00", &[1440, 60, 5])
            .unwrap();
        assert_eq!(ids.len(), 3);

        let upcoming = store.list_upcoming_reminders(10).unwrap();
        assert_eq!(upcoming.len(), 3);
        // Все времена — uniform UTC 'Z'; сортировка: сутки, час, 5 минут до события.
        assert_eq!(upcoming[0].remind_at_utc, "2026-12-17T10:00:00Z");
        assert_eq!(upcoming[1].remind_at_utc, "2026-12-18T09:00:00Z");
        assert_eq!(upcoming[2].remind_at_utc, "2026-12-18T09:55:00Z");
        assert_eq!(upcoming[0].event_at_utc, "2026-12-18T10:00:00Z");
    }

    /// Fix #3: событие сoffset +05:00 должно храниться и срабатывать в точный UTC-момент,
    /// а не на 5 часов позже.
    #[test]
    fn plus_five_offset_fires_at_exact_utc_instant() {
        let store = Store::open_in_memory().unwrap();
        // 15:00 в +05:00 == 10:00 UTC.
        store
            .add_reminder_stages("Отчёт", "2026-12-18T15:00:00+05:00", &[0, 30])
            .unwrap();

        let rows = store.list_upcoming_reminders(10).unwrap();
        assert_eq!(rows[0].event_at_utc, "2026-12-18T10:00:00Z");
        assert_eq!(rows[0].remind_at_utc, "2026-12-18T09:30:00Z");
        assert_eq!(rows[1].event_at_utc, "2026-12-18T10:00:00Z");
        assert_eq!(rows[1].remind_at_utc, "2026-12-18T10:00:00Z");

        // До 09:30 UTC ещё ничего не наступило; в 09:59:59 due только первая ступень; в 10:00 UTC обе.
        assert!(store
            .due_reminders("2026-12-18T09:29:59Z")
            .unwrap()
            .is_empty());
        assert_eq!(
            store.due_reminders("2026-12-18T09:59:59Z").unwrap().len(),
            1
        );
        let due = store.due_reminders("2026-12-18T10:00:00Z").unwrap();
        assert_eq!(due.len(), 2);
    }

    /// Fix #4: валидация lead_minutes — не больше 10 ступеней, lead в 0..=525_600.
    #[test]
    fn rejects_too_many_stages_and_bad_leads() {
        let store = Store::open_in_memory().unwrap();

        let many: Vec<i64> = (1..=11).collect();
        assert!(store
            .add_reminder_stages("x", "2026-12-18T10:00:00Z", &many)
            .is_err());

        let ten: Vec<i64> = (1..=10).collect();
        assert!(store
            .add_reminder_stages("x", "2026-12-18T10:00:00Z", &ten)
            .is_ok());

        assert!(store
            .add_reminder_stages("x", "2026-12-18T10:00:00Z", &[-1])
            .is_err());
        assert!(store
            .add_reminder_stages("x", "2026-12-18T10:00:00Z", &[525_601])
            .is_err());
        // Границы диапазона допустимы.
        assert!(store
            .add_reminder_stages("x", "2026-12-18T10:00:00Z", &[0, 525_600])
            .is_ok());
    }

    #[test]
    fn due_and_ack_flow() {
        let store = Store::open_in_memory().unwrap();
        let ids = store
            .add_reminder_stages("Сборы в дорогу", "2026-12-18T08:00:00+00:00", &[10])
            .unwrap();

        // Ещё не срок.
        assert!(store
            .due_reminders("2026-12-18T07:49:59Z")
            .unwrap()
            .is_empty());

        // Срок наступил.
        let due = store.due_reminders("2026-12-18T07:50:30Z").unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].id, ids[0]);

        // fired уходит из-под due и из upcoming.
        store.mark_reminder_fired(ids[0]).unwrap();
        assert!(store
            .due_reminders("2026-12-18T09:00:00Z")
            .unwrap()
            .is_empty());
        assert!(store.list_upcoming_reminders(10).unwrap().is_empty());

        // ack — финальное подтверждение, состав не меняется.
        store.ack_reminder(ids[0]).unwrap();
        assert!(store.list_upcoming_reminders(10).unwrap().is_empty());
    }

    #[test]
    fn pager_inbox_and_read() {
        let store = Store::open_in_memory().unwrap();
        let first = store
            .add_pager_message("Алиса", "bob", "Привет, ты тут?")
            .unwrap();
        store
            .add_pager_message("Карл", "bob", "Срочный вопрос")
            .unwrap();

        let unread = store.unread_pager_messages(10).unwrap();
        assert_eq!(unread.len(), 2);
        assert_eq!(unread[0].id, first);
        assert_eq!(unread[0].sender_name, "Алиса");

        store.mark_pager_read(first).unwrap();
        let unread = store.unread_pager_messages(10).unwrap();
        assert_eq!(unread.len(), 1);
        assert_eq!(unread[0].sender_name, "Карл");
    }
}
