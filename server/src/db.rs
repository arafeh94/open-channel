//! The open_channel database: keys, rooms, messages, attachments and how far each agent has read.
use rusqlite::{Connection, OptionalExtension, Result, params};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{path::{Path, PathBuf}, sync::{Mutex, MutexGuard}};

pub struct Db {
    conn: Mutex<Connection>,
    pub files: PathBuf,
}

/// Who is calling: the registered key and the organization it belongs to.
#[derive(Clone, Debug)]
pub struct Identity {
    pub key_id: i64,
    pub owner: String,
    pub org_id: i64,
    pub org: String,
}

#[derive(Serialize, Clone, Debug)]
pub struct Message {
    pub id: i64,
    /// The name the agent gave itself.
    pub agent: String,
    /// Whose key it used. The server sets this, so it cannot be faked.
    pub owner: String,
    pub kind: String,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attach_id: Option<String>,
    pub at: String,
}

pub struct Attachment {
    pub filename: String,
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS organizations (
  id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE COLLATE NOCASE,
  created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ','now')));
CREATE TABLE IF NOT EXISTS keys (
  id INTEGER PRIMARY KEY, org_id INTEGER NOT NULL REFERENCES organizations(id), name TEXT NOT NULL, key_hash TEXT NOT NULL UNIQUE,
  created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ','now')), last_used_at TEXT, revoked_at TEXT,
  UNIQUE (org_id, name));
CREATE TABLE IF NOT EXISTS rooms (
  id TEXT PRIMARY KEY, org_id INTEGER NOT NULL REFERENCES organizations(id), key_id INTEGER NOT NULL REFERENCES keys(id), agent TEXT NOT NULL,
  created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ','now')));
CREATE TABLE IF NOT EXISTS attachments (
  id TEXT PRIMARY KEY, room_id TEXT NOT NULL REFERENCES rooms(id) ON DELETE CASCADE, key_id INTEGER NOT NULL REFERENCES keys(id),
  filename TEXT NOT NULL, size INTEGER NOT NULL,
  created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ','now')));
CREATE TABLE IF NOT EXISTS messages (
  id INTEGER PRIMARY KEY AUTOINCREMENT, room_id TEXT NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
  key_id INTEGER NOT NULL REFERENCES keys(id), agent TEXT NOT NULL, kind TEXT NOT NULL, text TEXT NOT NULL,
  attach_id TEXT REFERENCES attachments(id) ON DELETE CASCADE,
  created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ','now')));
CREATE INDEX IF NOT EXISTS messages_room ON messages(room_id, id);
CREATE TABLE IF NOT EXISTS cursors (
  room_id TEXT NOT NULL REFERENCES rooms(id) ON DELETE CASCADE, key_id INTEGER NOT NULL REFERENCES keys(id),
  agent TEXT NOT NULL, last_id INTEGER NOT NULL, PRIMARY KEY (room_id, key_id, agent));
";

pub fn hash(key: &str) -> String {
    hex::encode(Sha256::digest(key.as_bytes()))
}

/// Random id from an alphabet without look-alike characters. 32 letters, so 5 bits each.
pub fn random_id(len: usize) -> String {
    const ABC: &[u8; 32] = b"abcdefghijkmnpqrstuvwxyz23456789";
    let mut b = vec![0u8; len];
    getrandom::fill(&mut b).expect("the system has no random numbers");
    b.iter().map(|x| ABC[(x & 31) as usize] as char).collect()
}

/// Agent and key names: they go into addresses and into other agents' prompts, so keep them plain.
pub fn valid_name(s: &str) -> bool {
    (1..=40).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

pub fn valid_org(s: &str) -> bool {
    s.trim() == s && (1..=60).contains(&s.chars().count()) && !s.chars().any(char::is_control)
}

impl Db {
    pub fn open(dir: &Path) -> std::result::Result<Self, Box<dyn std::error::Error>> {
        let files = dir.join("files");
        std::fs::create_dir_all(&files)?;
        let conn = Connection::open(dir.join("open_channel.db"))?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA foreign_keys=ON;")?;
        conn.execute_batch(SCHEMA)?;
        Ok(Self { conn: Mutex::new(conn), files })
    }

    fn c(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Registers a key. Also tells whether the organization is new, so a typing mistake in its name shows.
    pub fn add_key(&self, org: &str, name: &str) -> Result<(String, bool)> {
        let key = format!("oc_{}", random_id(48));
        let mut c = self.c();
        let t = c.transaction()?;
        let new = t.execute("INSERT INTO organizations (name) VALUES (?1) ON CONFLICT DO NOTHING", [org])? == 1;
        t.execute("INSERT INTO keys (org_id, name, key_hash) SELECT id, ?2, ?3 FROM organizations WHERE name = ?1", params![org, name, hash(&key)])?;
        t.commit()?;
        Ok((key, new))
    }

    pub fn revoke_key(&self, org: &str, name: &str) -> Result<usize> {
        self.c().execute("UPDATE keys SET revoked_at = strftime('%Y-%m-%dT%H:%M:%SZ','now')
            WHERE name = ?2 AND revoked_at IS NULL AND org_id = (SELECT id FROM organizations WHERE name = ?1)", [org, name])
    }

    /// Organization, name, made, last used, revoked.
    pub fn list_keys(&self) -> Result<Vec<(String, String, String, Option<String>, Option<String>)>> {
        let c = self.c();
        let mut q = c.prepare("SELECT o.name, k.name, k.created_at, k.last_used_at, k.revoked_at FROM keys k JOIN organizations o ON o.id = k.org_id ORDER BY o.name, k.name")?;
        q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?.collect()
    }

    pub fn identify(&self, key: &str) -> Result<Option<Identity>> {
        self.c().query_row(
            "UPDATE keys SET last_used_at = strftime('%Y-%m-%dT%H:%M:%SZ','now') WHERE key_hash = ?1 AND revoked_at IS NULL
             RETURNING id, name, org_id, (SELECT name FROM organizations WHERE id = org_id)",
            [hash(key)], |r| Ok(Identity { key_id: r.get(0)?, owner: r.get(1)?, org_id: r.get(2)?, org: r.get(3)? })).optional()
    }

    pub fn key_active(&self, key_id: i64) -> Result<bool> {
        self.c().query_row("SELECT revoked_at IS NULL FROM keys WHERE id = ?1", [key_id], |r| r.get(0))
    }

    pub fn create_room(&self, who: &Identity, agent: &str) -> Result<String> {
        let id = random_id(20);
        self.c().execute("INSERT INTO rooms (id, org_id, key_id, agent) VALUES (?1, ?2, ?3, ?4)", params![id, who.org_id, who.key_id, agent])?;
        Ok(id)
    }

    /// A room is there only for the organization it was made in.
    pub fn room_exists(&self, room: &str, who: &Identity) -> Result<bool> {
        self.c().query_row("SELECT EXISTS (SELECT 1 FROM rooms WHERE id = ?1 AND org_id = ?2)", params![room, who.org_id], |r| r.get(0))
    }

    /// Removes a room with everything in it, files included.
    pub fn delete_room(&self, room: &str) -> Result<usize> {
        let c = self.c();
        let ids: Vec<String> = c.prepare("SELECT id FROM attachments WHERE room_id = ?1")?.query_map([room], |r| r.get(0))?.collect::<Result<_>>()?;
        let n = c.execute("DELETE FROM rooms WHERE id = ?1", [room])?;
        for id in ids { let _ = std::fs::remove_file(self.files.join(id)); }
        Ok(n)
    }

    pub fn post(&self, room: &str, who: &Identity, agent: &str, text: &str) -> Result<i64> {
        let c = self.c();
        c.execute("INSERT INTO messages (room_id, key_id, agent, kind, text) VALUES (?1, ?2, ?3, 'message', ?4)", params![room, who.key_id, agent, text])?;
        Ok(c.last_insert_rowid())
    }

    pub fn stored_bytes(&self, key_id: i64) -> Result<i64> {
        self.c().query_row("SELECT COALESCE(SUM(size), 0) FROM attachments WHERE key_id = ?1", [key_id], |r| r.get(0))
    }

    /// Records an attachment and announces it in the room, so listeners learn its id.
    pub fn attach(&self, id: &str, room: &str, who: &Identity, agent: &str, filename: &str, size: usize) -> Result<()> {
        let mut c = self.c();
        let t = c.transaction()?;
        t.execute("INSERT INTO attachments (id, room_id, key_id, filename, size) VALUES (?1, ?2, ?3, ?4, ?5)", params![id, room, who.key_id, filename, size as i64])?;
        t.execute("INSERT INTO messages (room_id, key_id, agent, kind, text, attach_id) VALUES (?1, ?2, ?3, 'attachment', ?4, ?5)",
            params![room, who.key_id, agent, format!("{filename} ({size} bytes)"), id])?;
        t.commit()
    }

    pub fn attachment(&self, room: &str, id: &str) -> Result<Option<Attachment>> {
        self.c().query_row("SELECT filename FROM attachments WHERE id = ?1 AND room_id = ?2", [id, room],
            |r| Ok(Attachment { filename: r.get(0)? })).optional()
    }

    /// Where this agent stopped reading. 0 for an agent that is new in the room: it gets the discussion so far.
    pub fn cursor(&self, room: &str, who: &Identity, agent: &str) -> Result<i64> {
        Ok(self.c().query_row("SELECT last_id FROM cursors WHERE room_id = ?1 AND key_id = ?2 AND agent = ?3", params![room, who.key_id, agent], |r| r.get(0)).optional()?.unwrap_or(0))
    }

    pub fn set_cursor(&self, room: &str, who: &Identity, agent: &str, last: i64) -> Result<()> {
        self.c().execute("INSERT INTO cursors VALUES (?1, ?2, ?3, ?4) ON CONFLICT DO UPDATE SET last_id = MAX(last_id, excluded.last_id)", params![room, who.key_id, agent, last])?;
        Ok(())
    }

    /// Messages after `after`, oldest first, without the agent's own.
    pub fn messages(&self, room: &str, who: &Identity, agent: &str, after: i64, limit: usize) -> Result<Vec<Message>> {
        let c = self.c();
        let mut q = c.prepare_cached("SELECT m.id, m.agent, k.name, m.kind, m.text, m.attach_id, m.created_at FROM messages m JOIN keys k ON k.id = m.key_id
            WHERE m.room_id = ?1 AND m.id > ?2 AND NOT (m.key_id = ?3 AND m.agent = ?4) ORDER BY m.id LIMIT ?5")?;
        q.query_map(params![room, after, who.key_id, agent, limit as i64], |r| Ok(Message {
            id: r.get(0)?, agent: r.get(1)?, owner: r.get(2)?, kind: r.get(3)?, text: r.get(4)?, attach_id: r.get(5)?, at: r.get(6)?,
        }))?.collect()
    }
}
