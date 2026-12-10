//! SQLite-Datenbank: Benutzer, Anmeldesitzungen, Geräte, Adressbuch,
//! Protokoll und Einstellungen aus der Web-Oberfläche.

use std::{
    path::Path,
    sync::{Arc, Mutex},
};

use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::Serialize;

#[derive(Clone)]
pub struct Db {
    conn: Arc<Mutex<Connection>>,
}

const MIGRATIONS: &[&str] = &[r#"
CREATE TABLE users (
    id            INTEGER PRIMARY KEY,
    username      TEXT NOT NULL UNIQUE COLLATE NOCASE,
    display_name  TEXT NOT NULL DEFAULT '',
    email         TEXT NOT NULL DEFAULT '',
    password_hash TEXT,
    totp_secret   TEXT,
    totp_enabled  INTEGER NOT NULL DEFAULT 0,
    totp_last_step INTEGER NOT NULL DEFAULT 0,
    is_admin      INTEGER NOT NULL DEFAULT 0,
    disabled      INTEGER NOT NULL DEFAULT 0,
    oidc_sub      TEXT UNIQUE,
    created_at    INTEGER NOT NULL,
    last_login    INTEGER
);
CREATE TABLE recovery_codes (
    user_id   INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    code_hash TEXT NOT NULL,
    used      INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE sessions (
    token_hash TEXT PRIMARY KEY,
    user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    kind       TEXT NOT NULL,
    label      TEXT NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    last_seen  INTEGER NOT NULL
);
CREATE TABLE devices (
    device_id     TEXT PRIMARY KEY,
    public_key    TEXT NOT NULL,
    hostname      TEXT NOT NULL DEFAULT '',
    os            TEXT NOT NULL DEFAULT '',
    agent_version TEXT NOT NULL DEFAULT '',
    owner_id      INTEGER REFERENCES users(id) ON DELETE SET NULL,
    first_seen    INTEGER NOT NULL,
    last_seen     INTEGER NOT NULL
);
CREATE TABLE address_book (
    id         INTEGER PRIMARY KEY,
    user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    device_id  TEXT NOT NULL,
    alias      TEXT NOT NULL DEFAULT '',
    tags       TEXT NOT NULL DEFAULT '',
    note       TEXT NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL,
    UNIQUE (user_id, device_id)
);
CREATE TABLE audit (
    id        INTEGER PRIMARY KEY,
    ts        INTEGER NOT NULL,
    user_id   INTEGER,
    username  TEXT NOT NULL DEFAULT '',
    event     TEXT NOT NULL,
    device_id TEXT,
    ip        TEXT NOT NULL DEFAULT '',
    detail    TEXT NOT NULL DEFAULT ''
);
CREATE INDEX audit_ts ON audit(ts);
CREATE TABLE settings (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
"#];

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("{} anlegen", dir.display()))?;
        }
        let conn = Connection::open(path).with_context(|| format!("Datenbank {}", path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }
        Self::init(conn)
    }

    #[cfg(test)]
    pub fn memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.execute_batch("PRAGMA foreign_keys = ON; PRAGMA journal_mode = WAL; PRAGMA busy_timeout = 5000;")?;
        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        for (i, m) in MIGRATIONS.iter().enumerate().skip(version as usize) {
            conn.execute_batch(m).with_context(|| format!("Migration {}", i + 1))?;
            conn.execute_batch(&format!("PRAGMA user_version = {}", i + 1))?;
        }
        Ok(Self { conn: Arc::new(Mutex::new(conn)) })
    }

    /// Führt `f` mit der Verbindung in einem Blocking-Thread aus.
    pub async fn run<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Connection) -> rusqlite::Result<T> + Send + 'static,
    ) -> Result<T> {
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || {
            let c = conn.lock().expect("DB-Mutex");
            f(&c)
        })
        .await?
        .map_err(Into::into)
    }
}

// ------------------------------------------------------------------ Benutzer

#[derive(Debug, Clone, Serialize)]
pub struct User {
    pub id: i64,
    pub username: String,
    pub display_name: String,
    pub email: String,
    #[serde(skip)]
    pub password_hash: Option<String>,
    #[serde(skip)]
    pub totp_secret: Option<String>,
    pub totp_enabled: bool,
    #[serde(skip)]
    pub totp_last_step: i64,
    pub is_admin: bool,
    pub disabled: bool,
    pub oidc: bool,
    pub created_at: i64,
    pub last_login: Option<i64>,
}

const USER_COLS: &str = "id, username, display_name, email, password_hash, totp_secret, totp_enabled, \
    totp_last_step, is_admin, disabled, oidc_sub IS NOT NULL, created_at, last_login";

fn user_row(r: &Row) -> rusqlite::Result<User> {
    Ok(User {
        id: r.get(0)?,
        username: r.get(1)?,
        display_name: r.get(2)?,
        email: r.get(3)?,
        password_hash: r.get(4)?,
        totp_secret: r.get(5)?,
        totp_enabled: r.get(6)?,
        totp_last_step: r.get(7)?,
        is_admin: r.get(8)?,
        disabled: r.get(9)?,
        oidc: r.get(10)?,
        created_at: r.get(11)?,
        last_login: r.get(12)?,
    })
}

pub fn user_count(c: &Connection) -> rusqlite::Result<i64> {
    c.query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0))
}

pub fn user_by_id(c: &Connection, id: i64) -> rusqlite::Result<Option<User>> {
    c.query_row(&format!("SELECT {USER_COLS} FROM users WHERE id = ?1"), [id], user_row).optional()
}

pub fn user_by_name(c: &Connection, name: &str) -> rusqlite::Result<Option<User>> {
    c.query_row(&format!("SELECT {USER_COLS} FROM users WHERE username = ?1"), [name], user_row).optional()
}

pub fn user_by_oidc(c: &Connection, sub: &str) -> rusqlite::Result<Option<User>> {
    c.query_row(&format!("SELECT {USER_COLS} FROM users WHERE oidc_sub = ?1"), [sub], user_row).optional()
}

pub fn user_by_email(c: &Connection, email: &str) -> rusqlite::Result<Option<User>> {
    if email.is_empty() {
        return Ok(None);
    }
    c.query_row(&format!("SELECT {USER_COLS} FROM users WHERE email = ?1 COLLATE NOCASE"), [email], user_row).optional()
}

pub fn list_users(c: &Connection) -> rusqlite::Result<Vec<User>> {
    let mut st = c.prepare(&format!("SELECT {USER_COLS} FROM users ORDER BY username"))?;
    let rows = st.query_map([], user_row)?;
    rows.collect()
}

pub fn create_user(
    c: &Connection,
    username: &str,
    display_name: &str,
    email: &str,
    password_hash: Option<&str>,
    is_admin: bool,
    oidc_sub: Option<&str>,
) -> rusqlite::Result<i64> {
    c.execute(
        "INSERT INTO users (username, display_name, email, password_hash, is_admin, oidc_sub, created_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![username, display_name, email, password_hash, is_admin, oidc_sub, now()],
    )?;
    Ok(c.last_insert_rowid())
}

// ------------------------------------------------------------------ Anmeldesitzungen

/// Gültige Sitzung → Benutzer; aktualisiert `last_seen`.
pub fn session_user(c: &Connection, token_hash: &str) -> rusqlite::Result<Option<(User, String)>> {
    let found: Option<(i64, String)> = c
        .query_row(
            "SELECT user_id, kind FROM sessions WHERE token_hash = ?1 AND expires_at > ?2",
            params![token_hash, now()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((uid, kind)) = found else { return Ok(None) };
    c.execute("UPDATE sessions SET last_seen = ?2 WHERE token_hash = ?1", params![token_hash, now()])?;
    Ok(user_by_id(c, uid)?.filter(|u| !u.disabled).map(|u| (u, kind)))
}

pub fn create_session(c: &Connection, token_hash: &str, user_id: i64, kind: &str, label: &str, hours: u32) -> rusqlite::Result<()> {
    let t = now();
    c.execute("DELETE FROM sessions WHERE expires_at < ?1", [t])?;
    c.execute(
        "INSERT INTO sessions (token_hash, user_id, kind, label, created_at, expires_at, last_seen) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?5)",
        params![token_hash, user_id, kind, label, t, t + hours as i64 * 3600],
    )?;
    c.execute("UPDATE users SET last_login = ?2 WHERE id = ?1", params![user_id, t])?;
    Ok(())
}

// ------------------------------------------------------------------ Geräte

#[derive(Debug, Clone, Serialize)]
pub struct Device {
    pub device_id: String,
    #[serde(skip)]
    pub public_key: String,
    pub hostname: String,
    pub os: String,
    pub agent_version: String,
    pub owner_id: Option<i64>,
    pub owner: Option<String>,
    pub first_seen: i64,
    pub last_seen: i64,
}

const DEVICE_COLS: &str = "d.device_id, d.public_key, d.hostname, d.os, d.agent_version, d.owner_id, u.username, d.first_seen, d.last_seen";

fn device_row(r: &Row) -> rusqlite::Result<Device> {
    Ok(Device {
        device_id: r.get(0)?,
        public_key: r.get(1)?,
        hostname: r.get(2)?,
        os: r.get(3)?,
        agent_version: r.get(4)?,
        owner_id: r.get(5)?,
        owner: r.get(6)?,
        first_seen: r.get(7)?,
        last_seen: r.get(8)?,
    })
}

pub fn device(c: &Connection, id: &str) -> rusqlite::Result<Option<Device>> {
    c.query_row(
        &format!("SELECT {DEVICE_COLS} FROM devices d LEFT JOIN users u ON u.id = d.owner_id WHERE d.device_id = ?1"),
        [id],
        device_row,
    )
    .optional()
}

pub fn list_devices(c: &Connection) -> rusqlite::Result<Vec<Device>> {
    let mut st = c.prepare(&format!(
        "SELECT {DEVICE_COLS} FROM devices d LEFT JOIN users u ON u.id = d.owner_id ORDER BY d.hostname"
    ))?;
    let rows = st.query_map([], device_row)?;
    rows.collect()
}

/// Ergebnis der Geräte-Anmeldung (Trust on first use).
#[derive(Debug, PartialEq, Eq)]
pub enum KeyCheck {
    New,
    Known,
    Mismatch,
}

pub fn check_device_key(c: &Connection, info: &remvia_proto::DeviceInfo, public_key: &str) -> rusqlite::Result<KeyCheck> {
    let t = now();
    let os = serde_json::to_value(info.os).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default();
    match device(c, &info.device_id)? {
        Some(d) if d.public_key != public_key => Ok(KeyCheck::Mismatch),
        Some(_) => {
            c.execute(
                "UPDATE devices SET hostname = ?2, os = ?3, agent_version = ?4, last_seen = ?5 WHERE device_id = ?1",
                params![info.device_id, info.hostname, os, info.agent_version, t],
            )?;
            Ok(KeyCheck::Known)
        }
        None => {
            c.execute(
                "INSERT INTO devices (device_id, public_key, hostname, os, agent_version, first_seen, last_seen) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
                params![info.device_id, public_key, info.hostname, os, info.agent_version, t],
            )?;
            Ok(KeyCheck::New)
        }
    }
}

// ------------------------------------------------------------------ Adressbuch

#[derive(Debug, Clone, Serialize)]
pub struct BookEntry {
    pub id: i64,
    pub device_id: String,
    pub alias: String,
    pub tags: Vec<String>,
    pub note: String,
    pub hostname: Option<String>,
    pub os: Option<String>,
    pub last_seen: Option<i64>,
}

pub fn book(c: &Connection, user_id: i64) -> rusqlite::Result<Vec<BookEntry>> {
    let mut st = c.prepare(
        "SELECT b.id, b.device_id, b.alias, b.tags, b.note, d.hostname, d.os, d.last_seen \
         FROM address_book b LEFT JOIN devices d ON d.device_id = b.device_id \
         WHERE b.user_id = ?1 ORDER BY lower(CASE WHEN b.alias = '' THEN COALESCE(d.hostname, b.device_id) ELSE b.alias END)",
    )?;
    let rows = st.query_map([user_id], |r| {
        let tags: String = r.get(3)?;
        Ok(BookEntry {
            id: r.get(0)?,
            device_id: r.get(1)?,
            alias: r.get(2)?,
            tags: tags.split(',').map(str::trim).filter(|t| !t.is_empty()).map(str::to_string).collect(),
            note: r.get(4)?,
            hostname: r.get(5)?,
            os: r.get(6)?,
            last_seen: r.get(7)?,
        })
    })?;
    rows.collect()
}

/// Geräte-IDs, die ein Benutzer in der Geräteliste sehen darf.
pub fn visible_device_ids(c: &Connection, user: &User) -> rusqlite::Result<Vec<String>> {
    let sql = if user.is_admin {
        "SELECT device_id FROM devices"
    } else {
        "SELECT device_id FROM devices WHERE owner_id = ?1 UNION SELECT device_id FROM address_book WHERE user_id = ?1"
    };
    let mut st = c.prepare(sql)?;
    let rows = if user.is_admin {
        st.query_map([], |r| r.get(0))?.collect()
    } else {
        st.query_map([user.id], |r| r.get(0))?.collect()
    };
    rows
}

// ------------------------------------------------------------------ Protokoll

#[derive(Debug, Clone, Serialize)]
pub struct AuditEntry {
    pub ts: i64,
    pub username: String,
    pub event: String,
    pub device_id: Option<String>,
    pub ip: String,
    pub detail: String,
}

pub fn audit(c: &Connection, user: Option<&User>, event: &str, device_id: Option<&str>, ip: &str, detail: &str) -> rusqlite::Result<()> {
    c.execute(
        "INSERT INTO audit (ts, user_id, username, event, device_id, ip, detail) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![now(), user.map(|u| u.id), user.map(|u| u.username.as_str()).unwrap_or(""), event, device_id, ip, detail],
    )?;
    Ok(())
}

pub fn audit_list(c: &Connection, limit: u32, retention_days: u32) -> rusqlite::Result<Vec<AuditEntry>> {
    if retention_days > 0 {
        c.execute("DELETE FROM audit WHERE ts < ?1", [now() - retention_days as i64 * 86400])?;
    }
    let mut st = c.prepare("SELECT ts, username, event, device_id, ip, detail FROM audit ORDER BY id DESC LIMIT ?1")?;
    let rows = st.query_map([limit], |r| {
        Ok(AuditEntry {
            ts: r.get(0)?,
            username: r.get(1)?,
            event: r.get(2)?,
            device_id: r.get(3)?,
            ip: r.get(4)?,
            detail: r.get(5)?,
        })
    })?;
    rows.collect()
}

// ------------------------------------------------------------------ Einstellungen

pub fn settings(c: &Connection) -> rusqlite::Result<std::collections::HashMap<String, String>> {
    let mut st = c.prepare("SELECT key, value FROM settings")?;
    let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    rows.collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use remvia_proto::{DeviceInfo, Os};

    #[tokio::test]
    async fn tofu_and_visibility() {
        let db = Db::memory().unwrap();
        let info = DeviceInfo { device_id: "123456789".into(), hostname: "pc".into(), os: Os::Linux, agent_version: "1".into() };
        let i2 = info.clone();
        let res = db
            .run(move |c| {
                let a = check_device_key(c, &i2, "KEY1")?;
                let b = check_device_key(c, &i2, "KEY1")?;
                let m = check_device_key(c, &i2, "KEY2")?;
                Ok((a, b, m))
            })
            .await
            .unwrap();
        assert_eq!(res, (KeyCheck::New, KeyCheck::Known, KeyCheck::Mismatch));

        let (admin_ids, user_ids) = db
            .run(|c| {
                let a = create_user(c, "admin", "", "", None, true, None)?;
                let u = create_user(c, "anna", "", "", None, false, None)?;
                let admin = user_by_id(c, a)?.unwrap();
                let anna = user_by_id(c, u)?.unwrap();
                let before = visible_device_ids(c, &anna)?;
                c.execute("INSERT INTO address_book (user_id, device_id, created_at) VALUES (?1, '123456789', 0)", [u])?;
                assert!(before.is_empty());
                Ok((visible_device_ids(c, &admin)?, visible_device_ids(c, &anna)?))
            })
            .await
            .unwrap();
        assert_eq!(admin_ids, vec!["123456789"]);
        assert_eq!(user_ids, vec!["123456789"]);
    }
}
