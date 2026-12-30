//! SQLite-хранилище companion-контура: многоступенчатые напоминания
//! и pager-сообщения (входящие/прочитанные). Bundled SQLite, без внешних зависимостей.
//!
//! Все времена хранятся в ЕДИНОМ виде UTC: `to_rfc3339_opts(SecondsFormat::Secs, true)`
//! (суффикс 'Z'), поэтому лексикографическое сравнение строк в SQLite корректно.

use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use jiff::{SignedDuration, Timestamp};
use rusqlite::{params, Connection, Row};
use serde::{Deserialize, Serialize};

use crate::config::StationProfile;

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

CREATE TABLE IF NOT EXISTS station_profiles (
    station_alias TEXT PRIMARY KEY,
    profile       TEXT NOT NULL CHECK (profile IN ('adult', 'child')),
    updated_at    TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS radio_sessions (
    station_alias TEXT PRIMARY KEY,
    station_id    TEXT NOT NULL,
    station_name  TEXT NOT NULL,
    group_name    TEXT NOT NULL DEFAULT '',
    stream_url    TEXT NOT NULL,
    child_safe    INTEGER NOT NULL DEFAULT 0,
    updated_at    TEXT NOT NULL
);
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
    pub station_alias: Option<String>,
    pub fired_at_utc: Option<String>,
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

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RadioSessionRow {
    pub station_id: String,
    pub station_name: String,
    pub group_name: String,
    pub stream_url: String,
    pub child_safe: bool,
    pub updated_at: String,
}

fn row_to_reminder(r: &Row) -> rusqlite::Result<Reminder> {
    Ok(Reminder {
        id: r.get(0)?,
        title: r.get(1)?,
        event_at_utc: r.get(2)?,
        remind_at_utc: r.get(3)?,
        status: r.get(4)?,
        created_at: r.get(5)?,
        station_alias: r.get(6)?,
        fired_at_utc: r.get(7)?,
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
fn fmt_utc(ts: Timestamp) -> String {
    ts.strftime("%Y-%m-%dT%H:%M:%SZ").to_string()
}

fn now_utc() -> String {
    fmt_utc(Timestamp::now())
}

/// Канонический алиас станции: trim + lowercase.
fn normalize_station(alias: &str) -> String {
    alias.trim().to_lowercase()
}

#[cfg_attr(all(not(feature = "telegram"), not(test)), allow(dead_code))]
fn profile_to_str(profile: &StationProfile) -> &'static str {
    match profile {
        StationProfile::Adult => "adult",
        StationProfile::Child => "child",
    }
}

fn profile_from_str(s: &str) -> StationProfile {
    match s {
        "child" => StationProfile::Child,
        _ => StationProfile::Adult,
    }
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
        Self::migrate_reminders(&conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    /// Идемпотентная миграция: старая таблица reminders может не иметь
    /// station_alias (NULL = общая/взрослая) и fired_at_utc (NULL пока не fired).
    fn migrate_reminders(conn: &Connection) -> Result<()> {
        let cols: Vec<String> = {
            let mut stmt = conn.prepare("PRAGMA table_info(reminders)")?;
            let names = stmt
                .query_map([], |row| row.get::<_, String>(1))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            names
        };
        if !cols.iter().any(|c| c == "station_alias") {
            conn.execute("ALTER TABLE reminders ADD COLUMN station_alias TEXT", [])?;
        }
        if !cols.iter().any(|c| c == "fired_at_utc") {
            conn.execute("ALTER TABLE reminders ADD COLUMN fired_at_utc TEXT", [])?;
        }
        Ok(())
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
    #[cfg_attr(all(not(feature = "telegram"), not(test)), allow(dead_code))]
    pub fn add_reminder_stages(
        &self,
        title: &str,
        event_at_utc: &str,
        lead_minutes: &[i64],
    ) -> Result<Vec<i64>> {
        self.add_reminder_stages_for_station(title, event_at_utc, lead_minutes, None)
    }

    /// Многоступенчатое напоминание с привязкой к станции.
    /// Пустая строка после trim сохраняется как None (общая/взрослая станция),
    /// иначе нормализуется через normalize_station.
    pub fn add_reminder_stages_for_station(
        &self,
        title: &str,
        event_at_utc: &str,
        lead_minutes: &[i64],
        station_alias: Option<&str>,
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

        let event: Timestamp = event_at_utc
            .parse()
            .map_err(|_| StoreError::BadTime(event_at_utc.to_string()))?;
        let event_str = fmt_utc(event);

        let station = station_alias
            .map(normalize_station)
            .filter(|alias| !alias.is_empty());

        let now = now_utc();
        let conn = self.conn();
        let mut ids = Vec::with_capacity(lead_minutes.len());
        for lead in lead_minutes {
            let remind_at = fmt_utc(
                event
                    .checked_sub(SignedDuration::from_mins(*lead))
                    .map_err(|_| {
                        StoreError::BadInput(format!("lead_minutes {lead} overflows datetime"))
                    })?,
            );
            conn.execute(
                "INSERT INTO reminders (title, event_at_utc, remind_at_utc, status, created_at, station_alias)
                 VALUES (?1, ?2, ?3, 'scheduled', ?4, ?5)",
                params![title, event_str, remind_at, now, station],
            )?;
            ids.push(conn.last_insert_rowid());
        }
        Ok(ids)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn list_upcoming_reminders(&self, limit: i64) -> Result<Vec<Reminder>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT id, title, event_at_utc, remind_at_utc, status, created_at,
                    station_alias, fired_at_utc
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
            "SELECT id, title, event_at_utc, remind_at_utc, status, created_at,
                    station_alias, fired_at_utc
             FROM reminders
             WHERE status = 'scheduled' AND remind_at_utc <= ?1
             ORDER BY remind_at_utc ASC",
        )?;
        let rows = stmt.query_map(params![now_utc], row_to_reminder)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    #[cfg(test)]
    pub fn mark_reminder_fired(&self, id: i64) -> Result<()> {
        self.mark_reminder_fired_at(id, &now_utc())
    }

    // While scheduled, fired_at_utc is a short delivery lease. No extra
    // status or schema migration is required for a downgrade.
    pub fn claim_delivery(&self, r: &Reminder, stamp: &str) -> Result<bool> {
        Ok(self.conn().execute(
            "UPDATE reminders SET fired_at_utc=?2
             WHERE id=?1 AND status='scheduled' AND remind_at_utc=?3 AND remind_at_utc<=?2
             AND (fired_at_utc IS NULL OR fired_at_utc<=strftime('%Y-%m-%dT%H:%M:%SZ',?2,'-2 minutes'))",
            params![r.id, stamp, r.remind_at_utc],
        )? == 1)
    }

    pub fn delivery_current(&self, r: &Reminder, stamp: &str) -> Result<bool> {
        Ok(self.conn().query_row(
            "SELECT EXISTS(SELECT 1 FROM reminders WHERE id=?1 AND status='scheduled'
             AND fired_at_utc=?2 AND remind_at_utc=?3)",
            params![r.id, stamp, r.remind_at_utc],
            |row| row.get(0),
        )?)
    }

    pub fn release_delivery(&self, r: &Reminder, stamp: &str) -> Result<()> {
        self.conn().execute(
            "UPDATE reminders SET fired_at_utc=NULL
             WHERE id=?1 AND status='scheduled' AND fired_at_utc=?2 AND remind_at_utc=?3",
            params![r.id, stamp, r.remind_at_utc],
        )?;
        Ok(())
    }

    // A concurrent snooze or acknowledgement wins over a late delivery receipt.
    pub fn finish_delivery(&self, reminder: &Reminder, now: &str) -> Result<bool> {
        let changed = self.conn().execute(
            "UPDATE reminders SET status = 'fired', fired_at_utc = ?2
             WHERE id = ?1 AND status = 'scheduled' AND fired_at_utc = ?2 AND remind_at_utc = ?3",
            params![reminder.id, now, reminder.remind_at_utc],
        )?;
        Ok(changed == 1)
    }

    #[cfg(test)]
    /// Помечает напоминание fired и фиксирует момент срабатывания в UTC.
    pub fn mark_reminder_fired_at(&self, id: i64, fired_at_utc: &str) -> Result<()> {
        self.conn().execute(
            "UPDATE reminders SET status = 'fired', fired_at_utc = ?2 WHERE id = ?1",
            params![id, fired_at_utc],
        )?;
        Ok(())
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn ack_reminder(&self, id: i64) -> Result<()> {
        self.conn().execute(
            "UPDATE reminders SET status = 'acked' WHERE id = ?1",
            params![id],
        )?;
        Ok(())
    }

    /// Snooze: возвращает scheduled/fired в scheduled с новым remind_at_utc,
    /// fired_at_utc обнуляется. true, если строка изменена.
    #[cfg_attr(all(not(feature = "telegram"), not(test)), allow(dead_code))]
    pub fn snooze_reminder(&self, id: i64, new_remind_at_utc: &str) -> Result<bool> {
        let ts: Timestamp = new_remind_at_utc
            .parse()
            .map_err(|_| StoreError::BadTime(new_remind_at_utc.to_string()))?;
        let remind_at = fmt_utc(ts);
        let changed = self.conn().execute(
            "UPDATE reminders
             SET status = 'scheduled', remind_at_utc = ?2, fired_at_utc = NULL
             WHERE id = ?1 AND status IN ('scheduled', 'fired')",
            params![id, remind_at],
        )?;
        Ok(changed > 0)
    }

    /// Все fired-напоминания. Для child-профиля fail-closed: без станции пусто,
    /// с станцией только строки этой станции.
    pub fn list_fired_reminders(
        &self,
        caller_station: Option<&str>,
        is_child: bool,
    ) -> Result<Vec<Reminder>> {
        let conn = self.conn();
        if is_child {
            let alias = caller_station.map(normalize_station).unwrap_or_default();
            if alias.is_empty() {
                return Ok(Vec::new());
            }
            let mut stmt = conn.prepare(
                "SELECT id, title, event_at_utc, remind_at_utc, status, created_at,
                        station_alias, fired_at_utc
                 FROM reminders
                 WHERE status = 'fired' AND station_alias = ?1
                 ORDER BY fired_at_utc ASC, id ASC",
            )?;
            let rows = stmt.query_map(params![alias], row_to_reminder)?;
            return rows
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(Into::into);
        }
        let mut stmt = conn.prepare(
            "SELECT id, title, event_at_utc, remind_at_utc, status, created_at,
                    station_alias, fired_at_utc
             FROM reminders
             WHERE status = 'fired'
             ORDER BY fired_at_utc ASC, id ASC",
        )?;
        let rows = stmt.query_map([], row_to_reminder)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    /// Активные напоминания: fired (сначала) и scheduled, с тем же
    /// child/adult-фильтром и fail-closed по пустой станции.
    pub fn list_active_and_upcoming_reminders(
        &self,
        limit: i64,
        caller_station: Option<&str>,
        is_child: bool,
    ) -> Result<Vec<Reminder>> {
        let conn = self.conn();
        if is_child {
            let alias = caller_station.map(normalize_station).unwrap_or_default();
            if alias.is_empty() {
                return Ok(Vec::new());
            }
            let mut stmt = conn.prepare(
                "SELECT id, title, event_at_utc, remind_at_utc, status, created_at,
                        station_alias, fired_at_utc
                 FROM reminders
                 WHERE status IN ('fired', 'scheduled') AND station_alias = ?2
                 ORDER BY CASE status WHEN 'fired' THEN 0 ELSE 1 END,
                          COALESCE(fired_at_utc, remind_at_utc) ASC, id ASC
                 LIMIT ?1",
            )?;
            let rows = stmt.query_map(params![limit, alias], row_to_reminder)?;
            return rows
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(Into::into);
        }
        let mut stmt = conn.prepare(
            "SELECT id, title, event_at_utc, remind_at_utc, status, created_at,
                    station_alias, fired_at_utc
             FROM reminders
             WHERE status IN ('fired', 'scheduled')
             ORDER BY CASE status WHEN 'fired' THEN 0 ELSE 1 END,
                      COALESCE(fired_at_utc, remind_at_utc) ASC, id ASC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit], row_to_reminder)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    /// Ack с областью видимости: child ack-ит только строки своей станции,
    /// adult ack-ит любую. Без станции в child-роли - fail-closed false.
    pub fn ack_reminder_scoped(
        &self,
        id: i64,
        caller_station: Option<&str>,
        is_child: bool,
    ) -> Result<bool> {
        if is_child {
            let alias = match caller_station.map(normalize_station) {
                Some(alias) if !alias.is_empty() => alias,
                _ => return Ok(false),
            };
            let changed = self.conn().execute(
                "UPDATE reminders SET status = 'acked'
                 WHERE id = ?1 AND status IN ('scheduled', 'fired')
                   AND station_alias = ?2",
                params![id, alias],
            )?;
            return Ok(changed > 0);
        }
        let changed = self.conn().execute(
            "UPDATE reminders SET status = 'acked'
             WHERE id = ?1 AND status IN ('scheduled', 'fired')",
            params![id],
        )?;
        Ok(changed > 0)
    }

    /// Ack всех fired. Child ack-ит только свою станцию; без станции - fail-closed 0.
    /// Adult с указанной станцией ack-ит общие (NULL) и свои напоминания, не трогая
    /// явно привязанные к другой станции; без станции (например /ack all) - все.
    pub fn ack_all_fired_for_station(
        &self,
        caller_station: Option<&str>,
        is_child: bool,
    ) -> Result<usize> {
        let norm = caller_station
            .map(normalize_station)
            .filter(|alias| !alias.is_empty());
        if is_child {
            let Some(alias) = norm else {
                return Ok(0);
            };
            return Ok(self.conn().execute(
                "UPDATE reminders SET status = 'acked'
                 WHERE status = 'fired' AND station_alias = ?1",
                params![alias],
            )?);
        }
        if let Some(alias) = norm {
            return Ok(self.conn().execute(
                "UPDATE reminders SET status = 'acked'
                 WHERE status = 'fired' AND (station_alias IS NULL OR station_alias = ?1)",
                params![alias],
            )?);
        }
        Ok(self.conn().execute(
            "UPDATE reminders SET status = 'acked' WHERE status = 'fired'",
            [],
        )?)
    }

    /// Профиль станции: ключ - нормализованный alias, значение 'adult'/'child'.
    pub fn get_station_profile(
        &self,
        alias: &str,
        default: StationProfile,
    ) -> Result<StationProfile> {
        let conn = self.conn();
        let mut stmt =
            conn.prepare("SELECT profile FROM station_profiles WHERE station_alias = ?1")?;
        let mut rows = stmt.query_map(params![normalize_station(alias)], |row| {
            row.get::<_, String>(0)
        })?;
        match rows.next() {
            Some(profile) => Ok(profile_from_str(&profile?)),
            None => Ok(default),
        }
    }

    /// Upsert профиля станции (перезапись по ключу station_alias).
    #[cfg_attr(all(not(feature = "telegram"), not(test)), allow(dead_code))]
    pub fn set_station_profile(&self, alias: &str, profile: StationProfile) -> Result<()> {
        let conn = self.conn();
        conn.execute(
            "INSERT INTO station_profiles (station_alias, profile, updated_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(station_alias) DO UPDATE SET
                profile = excluded.profile,
                updated_at = excluded.updated_at",
            params![
                normalize_station(alias),
                profile_to_str(&profile),
                now_utc()
            ],
        )?;
        Ok(())
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn list_station_profiles(&self) -> Result<Vec<(String, StationProfile)>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT station_alias, profile FROM station_profiles ORDER BY station_alias ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            let alias: String = row.get(0)?;
            let profile: String = row.get(1)?;
            Ok((alias, profile_from_str(&profile)))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    /// Last known radio session for a station (keyed by normalized alias).
    pub fn get_radio_session(&self, station_alias: &str) -> Result<Option<RadioSessionRow>> {
        let alias = {
            let normalized = normalize_station(station_alias);
            if normalized.is_empty() {
                "default".to_string()
            } else {
                normalized
            }
        };
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT station_id, station_name, group_name, stream_url, child_safe, updated_at
             FROM radio_sessions
             WHERE station_alias = ?1",
        )?;
        let mut rows = stmt.query_map(params![alias], |row| {
            Ok(RadioSessionRow {
                station_id: row.get(0)?,
                station_name: row.get(1)?,
                group_name: row.get(2)?,
                stream_url: row.get(3)?,
                child_safe: row.get(4)?,
                updated_at: row.get(5)?,
            })
        })?;
        match rows.next() {
            Some(r) => Ok(Some(r?)),
            None => Ok(None),
        }
    }

    /// Upsert the radio session for a station (overwrite by normalized alias).
    pub fn set_radio_session(&self, station_alias: &str, row: &RadioSessionRow) -> Result<()> {
        let alias = {
            let normalized = normalize_station(station_alias);
            if normalized.is_empty() {
                "default".to_string()
            } else {
                normalized
            }
        };
        let updated_at = if row.updated_at.is_empty() {
            now_utc()
        } else {
            row.updated_at.clone()
        };
        let conn = self.conn();
        conn.execute(
            "INSERT INTO radio_sessions
                (station_alias, station_id, station_name, group_name, stream_url, child_safe, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(station_alias) DO UPDATE SET
                station_id = excluded.station_id,
                station_name = excluded.station_name,
                group_name = excluded.group_name,
                stream_url = excluded.stream_url,
                child_safe = excluded.child_safe,
                updated_at = excluded.updated_at",
            params![
                alias,
                row.station_id,
                row.station_name,
                row.group_name,
                row.stream_url,
                row.child_safe,
                updated_at,
            ],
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
    #[test]
    fn late_delivery_does_not_override_a_snooze() {
        let s = super::Store::open_in_memory().unwrap();
        let id = s
            .add_reminder_stages("test", "2030-01-01T10:00:00Z", &[0])
            .unwrap()[0];
        let r = s.due_reminders("2030-01-01T10:00:00Z").unwrap().remove(0);
        let first = "2030-01-01T10:00:00Z";
        let retry = "2030-01-01T10:02:01Z";
        assert!(s.claim_delivery(&r, first).unwrap());
        assert!(!s.claim_delivery(&r, first).unwrap());
        assert!(s.delivery_current(&r, first).unwrap());
        assert!(s.claim_delivery(&r, retry).unwrap());
        assert!(!s.delivery_current(&r, first).unwrap());
        assert!(!s.finish_delivery(&r, first).unwrap());
        s.snooze_reminder(id, "2030-01-01T10:10:00Z").unwrap();
        assert!(!s.delivery_current(&r, retry).unwrap());
        assert!(!s.finish_delivery(&r, retry).unwrap());
        assert!(!s.finish_delivery(&r, "2030-01-01T10:00:00Z").unwrap());
    }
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

    #[test]
    fn station_profiles_crud() {
        let store = Store::open_in_memory().unwrap();

        // Get без записи возвращает default.
        assert_eq!(
            profile_to_str(
                &store
                    .get_station_profile("plum", StationProfile::Adult)
                    .unwrap()
            ),
            "adult"
        );
        assert_eq!(
            profile_to_str(
                &store
                    .get_station_profile("kitchen", StationProfile::Child)
                    .unwrap()
            ),
            "child"
        );

        // Set + перезапись по тому же ключу (нормализация: trim + lowercase).
        store
            .set_station_profile("  Plum ", StationProfile::Child)
            .unwrap();
        assert_eq!(
            profile_to_str(
                &store
                    .get_station_profile("plum", StationProfile::Adult)
                    .unwrap()
            ),
            "child"
        );

        // List: сортировка по ключу, перезапись child -> adult видна.
        store
            .set_station_profile("cucumber", StationProfile::Child)
            .unwrap();
        store
            .set_station_profile("plum", StationProfile::Adult)
            .unwrap();
        let list = store.list_station_profiles().unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].0, "cucumber");
        assert_eq!(profile_to_str(&list[0].1), "child");
        assert_eq!(list[1].0, "plum");
        assert_eq!(profile_to_str(&list[1].1), "adult");
    }

    #[test]
    fn migration_adds_columns_idempotently() {
        let conn = Connection::open_in_memory().unwrap();
        // Старая схема reminders без station_alias и fired_at_utc.
        conn.execute_batch(
            "CREATE TABLE reminders (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 title TEXT NOT NULL,
                 event_at_utc TEXT NOT NULL,
                 remind_at_utc TEXT NOT NULL,
                 status TEXT NOT NULL DEFAULT 'scheduled',
                 created_at TEXT NOT NULL
             );
             INSERT INTO reminders (title, event_at_utc, remind_at_utc, status, created_at)
             VALUES ('legacy', '2026-12-20T10:00:00Z', '2026-12-20T09:55:00Z', 'scheduled',
                     '2026-12-20T09:00:00Z');",
        )
        .unwrap();

        let store = Store::new(conn).unwrap();

        // Колонки добавлены; legacy-строка читается, новые поля NULL.
        let legacy = store.list_upcoming_reminders(10).unwrap();
        assert_eq!(legacy.len(), 1);
        assert_eq!(legacy[0].title, "legacy");
        assert_eq!(legacy[0].station_alias, None);
        assert_eq!(legacy[0].fired_at_utc, None);

        // Повторный прогон миграции идемпотентен.
        {
            let conn_guard = store.conn();
            Store::migrate_reminders(&conn_guard).unwrap();
            let mut stmt = conn_guard.prepare("PRAGMA table_info(reminders)").unwrap();
            let cols: Vec<String> = stmt
                .query_map([], |row| row.get::<_, String>(1))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap();
            assert!(cols.contains(&"station_alias".to_string()));
            assert!(cols.contains(&"fired_at_utc".to_string()));
        }
        // Store по-прежнему работает после повторной миграции.
        assert_eq!(store.list_upcoming_reminders(10).unwrap().len(), 1);
    }

    #[test]
    fn scoped_child_and_adult_visibility() {
        let store = Store::open_in_memory().unwrap();
        let plum = store
            .add_reminder_stages_for_station(
                "Взрослые дела",
                "2026-12-25T10:00:00Z",
                &[10],
                Some("  Plum "),
            )
            .unwrap();
        let cucumber = store
            .add_reminder_stages_for_station(
                "Детские мультики",
                "2026-12-25T10:00:00Z",
                &[10],
                Some("cucumber"),
            )
            .unwrap();

        // Adult видит все scheduled; child только свою станцию (alias нормализуется).
        assert_eq!(
            store
                .list_active_and_upcoming_reminders(10, None, false)
                .unwrap()
                .len(),
            2
        );
        let child_rows = store
            .list_active_and_upcoming_reminders(10, Some("CUCUMBER"), true)
            .unwrap();
        assert_eq!(child_rows.len(), 1);
        assert_eq!(child_rows[0].id, cucumber[0]);
        // Fail-closed: child без станции не видит ничего.
        assert!(store
            .list_active_and_upcoming_reminders(10, None, true)
            .unwrap()
            .is_empty());
        assert!(store
            .list_active_and_upcoming_reminders(10, Some("   "), true)
            .unwrap()
            .is_empty());
        assert!(store.list_fired_reminders(None, true).unwrap().is_empty());

        // Fired: adult видит все, child только свои; сортировка по fired_at_utc ASC.
        store
            .mark_reminder_fired_at(cucumber[0], "2026-12-25T09:50:00Z")
            .unwrap();
        store
            .mark_reminder_fired_at(plum[0], "2026-12-25T09:50:01Z")
            .unwrap();
        let fired = store.list_fired_reminders(None, false).unwrap();
        assert_eq!(fired.len(), 2);
        assert_eq!(fired[0].id, cucumber[0]);
        assert_eq!(
            fired[0].fired_at_utc.as_deref(),
            Some("2026-12-25T09:50:00Z")
        );
        let child_fired = store.list_fired_reminders(Some("cucumber"), true).unwrap();
        assert_eq!(child_fired.len(), 1);
        assert_eq!(child_fired[0].id, cucumber[0]);

        // Snooze: child-напоминание уходит обратно в scheduled, fired_at_utc NULL.
        assert!(store
            .snooze_reminder(cucumber[0], "2026-12-25T11:00:00+05:00")
            .unwrap());
        let after = store
            .list_active_and_upcoming_reminders(10, Some("cucumber"), true)
            .unwrap();
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].id, cucumber[0]);
        assert_eq!(after[0].status, "scheduled");
        assert_eq!(after[0].remind_at_utc, "2026-12-25T06:00:00Z");
        assert_eq!(after[0].fired_at_utc, None);

        // Ack scoped: чужая станция в child-роли не ack-ит.
        assert!(!store
            .ack_reminder_scoped(plum[0], Some("cucumber"), true)
            .unwrap());
        // Adult ack-ит, child ack-ит только свою станцию.
        assert!(store.ack_reminder_scoped(plum[0], None, false).unwrap());
        assert!(store
            .ack_reminder_scoped(cucumber[0], Some("cucumber"), true)
            .unwrap());
        // Повторный ack того же id - false (status уже acked).
        assert!(!store
            .ack_reminder_scoped(cucumber[0], Some("cucumber"), true)
            .unwrap());

        // Fail-closed ack: child без станции.
        let plum2 = store
            .add_reminder_stages_for_station("Еще одно", "2026-12-26T10:00:00Z", &[0], Some("plum"))
            .unwrap();
        store
            .mark_reminder_fired_at(plum2[0], "2026-12-26T10:00:00Z")
            .unwrap();
        assert!(!store.ack_reminder_scoped(plum2[0], None, true).unwrap());
        assert!(!store
            .ack_reminder_scoped(plum2[0], Some("cucumber"), true)
            .unwrap());

        // ack_all: child ack-ит только свою станцию; adult со станцией ack-ит NULL + свою,
        // не задевая чужую; adult без станции (/ack all) ack-ит все.
        let shared = store
            .add_reminder_stages_for_station("Общее", "2026-12-26T11:00:00Z", &[0], None)
            .unwrap();
        let adult_own = store
            .add_reminder_stages_for_station("Миди", "2026-12-26T11:00:00Z", &[0], Some("midi"))
            .unwrap();
        store
            .mark_reminder_fired_at(shared[0], "2026-12-26T11:00:00Z")
            .unwrap();
        store
            .mark_reminder_fired_at(adult_own[0], "2026-12-26T11:00:00Z")
            .unwrap();
        // Adult midi ack-ит shared и midi, но не plum.
        assert_eq!(
            store
                .ack_all_fired_for_station(Some("midi"), false)
                .unwrap(),
            2
        );
        let remaining = store.list_fired_reminders(None, false).unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].id, plum2[0]);
        assert_eq!(
            store.ack_all_fired_for_station(Some("plum"), true).unwrap(),
            1
        );
        assert_eq!(store.ack_all_fired_for_station(None, true).unwrap(), 0);
        assert!(store.list_fired_reminders(None, false).unwrap().is_empty());
        assert_eq!(store.ack_all_fired_for_station(None, false).unwrap(), 0);
    }

    #[test]
    fn radio_sessions_round_trip_upsert_and_alias_normalization() {
        let store = Store::open_in_memory().unwrap();

        let row = RadioSessionRow {
            station_id: "station-42".to_string(),
            station_name: "Jazz FM".to_string(),
            group_name: "music".to_string(),
            stream_url: "https://stream.example.org/jazz".to_string(),
            child_safe: true,
            updated_at: "2026-12-26T10:00:00Z".to_string(),
        };

        store.set_radio_session("  PLUM  ", &row).unwrap();
        assert_eq!(store.get_radio_session("plum").unwrap(), Some(row.clone()));
        assert_eq!(
            store.get_radio_session("  PlUm ").unwrap(),
            Some(row.clone())
        );

        let updated = RadioSessionRow {
            station_name: "Classic FM".to_string(),
            child_safe: false,
            ..row.clone()
        };
        store.set_radio_session("plum", &updated).unwrap();
        let got = store.get_radio_session("plum").unwrap().unwrap();
        assert_eq!(got.station_name, "Classic FM");
        assert!(!got.child_safe);

        let fresh = RadioSessionRow {
            station_id: "station-7".to_string(),
            station_name: "News".to_string(),
            group_name: String::new(),
            stream_url: "https://stream.example.org/news".to_string(),
            child_safe: false,
            updated_at: String::new(),
        };
        store.set_radio_session("   ", &fresh).unwrap();
        let got = store.get_radio_session("default").unwrap().unwrap();
        assert_eq!(got.station_id, "station-7");
        assert!(!got.updated_at.is_empty());
    }
}
