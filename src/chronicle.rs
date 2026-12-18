//! The Hall's SQLite database.
use crate::protocol::Missive;
use anyhow::Result;
use rusqlite::{Connection, Row, params};
use std::{
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

pub const DAY: i64 = 24 * 60 * 60;
const KEPT_FOR: i64 = 30 * DAY;

const SCHEMA: &str = "
PRAGMA foreign_keys = ON;
PRAGMA secure_delete = ON;
CREATE TABLE IF NOT EXISTS members (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    sovereign INTEGER NOT NULL DEFAULT 0,
    standing TEXT NOT NULL,
    token_hash TEXT NOT NULL UNIQUE,
    rang_at INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS summons (
    name TEXT PRIMARY KEY,
    secret_hash TEXT NOT NULL UNIQUE,
    expires_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS envoys (
    id INTEGER PRIMARY KEY,
    member INTEGER NOT NULL REFERENCES members(id) ON DELETE CASCADE,
    folder TEXT NOT NULL,
    branch TEXT,
    status TEXT,
    issue TEXT,
    part TEXT,
    departed INTEGER NOT NULL DEFAULT 0,
    last_seen INTEGER NOT NULL,
    wakes INTEGER NOT NULL DEFAULT 0,
    UNIQUE (member, folder)
);
CREATE TABLE IF NOT EXISTS missives (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    sent_at INTEGER NOT NULL,
    sender TEXT NOT NULL,
    sender_member INTEGER REFERENCES members(id),
    sender_envoy INTEGER REFERENCES envoys(id) ON DELETE SET NULL,
    recipient TEXT,
    recipient_member INTEGER REFERENCES members(id),
    oyez INTEGER NOT NULL,
    asks INTEGER NOT NULL,
    link TEXT,
    reply_to INTEGER,
    body TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS missives_by_time ON missives (sent_at);
CREATE TABLE IF NOT EXISTS inbox (
    envoy INTEGER NOT NULL REFERENCES envoys(id) ON DELETE CASCADE,
    missive INTEGER NOT NULL REFERENCES missives(id) ON DELETE CASCADE,
    PRIMARY KEY (envoy, missive)
);
CREATE TABLE IF NOT EXISTS mutes (
    envoy INTEGER NOT NULL REFERENCES envoys(id) ON DELETE CASCADE,
    member INTEGER NOT NULL REFERENCES members(id) ON DELETE CASCADE,
    PRIMARY KEY (envoy, member)
);";

/// The columns `read_missive` expects, from a table or alias called `m`.
pub const MISSIVE: &str = "m.id, m.sent_at, m.sender, m.recipient, m.oyez, m.asks, m.link, m.reply_to, m.body";

pub fn open(path: &Path) -> Result<Connection> {
    let db = Connection::open(path)?;
    db.execute_batch(SCHEMA)?;
    expire(&db)?;
    Ok(db)
}

/// Forgets Missives and Envoys older than 30 days.
pub fn expire(db: &Connection) -> Result<()> {
    let limit = now() - KEPT_FOR;
    db.execute("DELETE FROM missives WHERE sent_at < ?1", [limit])?;
    db.execute("DELETE FROM envoys WHERE last_seen < ?1", [limit])?;
    db.execute("DELETE FROM summons WHERE expires_at < ?1", [now()])?;
    Ok(())
}

pub fn read_missive(row: &Row) -> rusqlite::Result<Missive> {
    Ok(Missive {
        id: row.get(0)?,
        sent_at: row.get(1)?,
        from: row.get(2)?,
        to: row.get(3)?,
        oyez: row.get(4)?,
        asks: row.get(5)?,
        link: row.get(6)?,
        reply_to: row.get(7)?,
        body: row.get(8)?,
    })
}

/// Missives this person may see, oldest first: proclamations, and dispatches they sent or received.
pub fn visible(db: &Connection, member: i64, after: i64, limit: u32) -> Result<Vec<Missive>> {
    let mut query = db.prepare_cached(&format!(
        "SELECT * FROM (SELECT {MISSIVE} FROM missives m
         WHERE m.id > ?2 AND (m.recipient_member IS NULL OR ?1 IN (m.recipient_member, m.sender_member))
         ORDER BY m.id DESC LIMIT ?3) ORDER BY 1"
    ))?;
    let missives = query.query_map(params![member, after, limit], read_missive)?;
    Ok(missives.collect::<rusqlite::Result<_>>()?)
}

pub fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_secs() as i64)
}
