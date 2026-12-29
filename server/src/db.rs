//! The open_channel database (MySQL HeatWave): keys, rooms, messages, attachments and how far each agent has read.
//! The attached files themselves are in a folder on the server.
use mysql_async::{Conn, Opts, OptsBuilder, Pool, SslOpts, TxOpts, params, prelude::Queryable};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{path::{Path, PathBuf}, sync::Arc, time::Duration};
use tokio::sync::Mutex;

/// Messages and attachments are removed after this many days.
pub const KEEP_DAYS: u32 = 7;

pub type Result<T> = std::result::Result<T, mysql_async::Error>;

#[derive(Clone)]
pub struct Db {
    pool: Pool,
    /// One write into rooms at a time: message ids then become visible in order, and a listener never skips one.
    writing: Arc<Mutex<()>>,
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

// Names and ids are compared exactly; an organization's name without regard to upper and lower case.
const SCHEMA: [&str; 6] = [
"CREATE TABLE IF NOT EXISTS organizations (
  id BIGINT PRIMARY KEY AUTO_INCREMENT, name VARCHAR(60) CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_as_ci NOT NULL UNIQUE,
  created_at DATETIME NOT NULL DEFAULT (UTC_TIMESTAMP()))",
"CREATE TABLE IF NOT EXISTS api_keys (
  id BIGINT PRIMARY KEY AUTO_INCREMENT, org_id BIGINT NOT NULL, name VARCHAR(40) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
  key_hash CHAR(64) CHARACTER SET ascii COLLATE ascii_bin NOT NULL UNIQUE,
  created_at DATETIME NOT NULL DEFAULT (UTC_TIMESTAMP()), last_used_at DATETIME, revoked_at DATETIME,
  UNIQUE (org_id, name), FOREIGN KEY (org_id) REFERENCES organizations(id))",
"CREATE TABLE IF NOT EXISTS rooms (
  id VARCHAR(20) CHARACTER SET ascii COLLATE ascii_bin PRIMARY KEY, org_id BIGINT NOT NULL, key_id BIGINT NOT NULL,
  agent VARCHAR(40) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
  created_at DATETIME NOT NULL DEFAULT (UTC_TIMESTAMP()), INDEX (created_at),
  FOREIGN KEY (org_id) REFERENCES organizations(id), FOREIGN KEY (key_id) REFERENCES api_keys(id))",
"CREATE TABLE IF NOT EXISTS attachments (
  id VARCHAR(20) CHARACTER SET ascii COLLATE ascii_bin PRIMARY KEY, room_id VARCHAR(20) CHARACTER SET ascii COLLATE ascii_bin NOT NULL,
  key_id BIGINT NOT NULL, filename VARCHAR(120) CHARACTER SET utf8mb4 NOT NULL, size BIGINT NOT NULL,
  created_at DATETIME NOT NULL DEFAULT (UTC_TIMESTAMP()), INDEX (created_at),
  FOREIGN KEY (room_id) REFERENCES rooms(id) ON DELETE CASCADE, FOREIGN KEY (key_id) REFERENCES api_keys(id))",
"CREATE TABLE IF NOT EXISTS messages (
  id BIGINT PRIMARY KEY AUTO_INCREMENT, room_id VARCHAR(20) CHARACTER SET ascii COLLATE ascii_bin NOT NULL, key_id BIGINT NOT NULL,
  agent VARCHAR(40) CHARACTER SET ascii COLLATE ascii_bin NOT NULL, kind VARCHAR(20) CHARACTER SET ascii NOT NULL,
  text MEDIUMTEXT CHARACTER SET utf8mb4 NOT NULL, attach_id VARCHAR(20) CHARACTER SET ascii COLLATE ascii_bin,
  created_at DATETIME NOT NULL DEFAULT (UTC_TIMESTAMP()), INDEX (room_id, id), INDEX (created_at),
  FOREIGN KEY (room_id) REFERENCES rooms(id) ON DELETE CASCADE, FOREIGN KEY (key_id) REFERENCES api_keys(id),
  FOREIGN KEY (attach_id) REFERENCES attachments(id) ON DELETE CASCADE)",
"CREATE TABLE IF NOT EXISTS read_positions (
  room_id VARCHAR(20) CHARACTER SET ascii COLLATE ascii_bin NOT NULL, key_id BIGINT NOT NULL,
  agent VARCHAR(40) CHARACTER SET ascii COLLATE ascii_bin NOT NULL, last_id BIGINT NOT NULL, PRIMARY KEY (room_id, key_id, agent),
  FOREIGN KEY (room_id) REFERENCES rooms(id) ON DELETE CASCADE, FOREIGN KEY (key_id) REFERENCES api_keys(id))",
];
const TIME: &str = "'%Y-%m-%dT%H:%i:%sZ'";

/// HeatWave signs its certificate itself: the connection is encrypted, and stays inside the private network.
fn options(o: Opts) -> OptsBuilder {
    OptsBuilder::from_opts(o).ssl_opts(SslOpts::default().with_danger_accept_invalid_certs(true).with_danger_skip_domain_validation(true))
        .tcp_keepalive(Some(Duration::from_secs(30))).prefer_socket(false)
}

/// Makes the database and its own login, which can reach nothing else. Returns the address to connect with.
pub async fn setup(host: &str, admin: &str, password: &str) -> Result<String> {
    let (host, port) = host.split_once(':').map_or((host, 3306), |(h, p)| (h, p.parse().unwrap_or(3306)));
    let mut c = Conn::new(options(OptsBuilder::default().ip_or_hostname(host).tcp_port(port).user(Some(admin)).pass(Some(password)).into())).await?;
    let own = format!("{}-aA1", random_id(40));
    c.query_drop("CREATE DATABASE IF NOT EXISTS open_channel CHARACTER SET utf8mb4").await?;
    c.query_drop(format!("CREATE USER IF NOT EXISTS 'open_channel'@'%' IDENTIFIED WITH caching_sha2_password BY '{own}'")).await?;
    c.query_drop(format!("ALTER USER 'open_channel'@'%' IDENTIFIED WITH caching_sha2_password BY '{own}'")).await?;
    c.query_drop("GRANT SELECT, INSERT, UPDATE, DELETE, CREATE, ALTER, DROP, INDEX, REFERENCES ON open_channel.* TO 'open_channel'@'%'").await?;
    c.disconnect().await?;
    Ok(format!("mysql://open_channel:{own}@{host}:{port}/open_channel"))
}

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

/// Ids of rooms and attachments, as random_id makes them.
fn valid_id(s: &str) -> bool {
    s.len() == 20 && s.bytes().all(|b| b.is_ascii_alphanumeric())
}

impl Db {
    pub async fn open(address: &str, dir: &Path) -> std::result::Result<Self, Box<dyn std::error::Error>> {
        let files = dir.join("files");
        std::fs::create_dir_all(&files)?;
        let db = Self { pool: Pool::new(options(Opts::from_url(address.trim())?)), writing: Arc::default(), files };
        let mut c = db.c().await?;
        for t in SCHEMA { c.query_drop(t).await?; }
        drop(c);
        Ok(db)
    }

    pub async fn close(self) -> Result<()> {
        self.pool.disconnect().await
    }

    async fn c(&self) -> Result<Conn> {
        tokio::time::timeout(Duration::from_secs(10), self.pool.get_conn()).await
            .unwrap_or_else(|_| Err(std::io::Error::from(std::io::ErrorKind::TimedOut).into()))
    }

    /// Registers a key. Also tells whether the organization is new, so a typing mistake in its name shows.
    pub async fn add_key(&self, org: &str, name: &str) -> Result<(String, bool)> {
        let key = format!("oc_{}", random_id(48));
        let mut c = self.c().await?;
        let mut t = c.start_transaction(TxOpts::default()).await?;
        t.exec_drop("INSERT INTO organizations (name) VALUES (?) ON DUPLICATE KEY UPDATE id = id", (org,)).await?;
        let new = t.affected_rows() == 1;
        t.exec_drop("INSERT INTO api_keys (org_id, name, key_hash) SELECT id, ?, ? FROM organizations WHERE name = ?", (name, hash(&key), org)).await?;
        t.commit().await?;
        Ok((key, new))
    }

    pub async fn revoke_key(&self, org: &str, name: &str) -> Result<u64> {
        let mut c = self.c().await?;
        c.exec_drop("UPDATE api_keys SET revoked_at = UTC_TIMESTAMP()
            WHERE name = ? AND revoked_at IS NULL AND org_id = (SELECT id FROM organizations WHERE name = ?)", (name, org)).await?;
        Ok(c.affected_rows())
    }

    /// Organization, name, made, last used, revoked.
    pub async fn list_keys(&self) -> Result<Vec<(String, String, String, Option<String>, Option<String>)>> {
        self.c().await?.query(format!("SELECT o.name, k.name, DATE_FORMAT(k.created_at, {TIME}), DATE_FORMAT(k.last_used_at, {TIME}), DATE_FORMAT(k.revoked_at, {TIME})
            FROM api_keys k JOIN organizations o ON o.id = k.org_id ORDER BY o.name, k.name")).await
    }

    pub async fn identify(&self, key: &str) -> Result<Option<Identity>> {
        let mut c = self.c().await?;
        let row: Option<(i64, String, i64, String, bool)> = c.exec_first("SELECT k.id, k.name, o.id, o.name, COALESCE(k.last_used_at < UTC_TIMESTAMP() - INTERVAL 1 MINUTE, TRUE)
            FROM api_keys k JOIN organizations o ON o.id = k.org_id WHERE k.key_hash = ? AND k.revoked_at IS NULL", (hash(key),)).await?;
        let Some((key_id, owner, org_id, org, note)) = row else { return Ok(None) };
        if note { c.exec_drop("UPDATE api_keys SET last_used_at = UTC_TIMESTAMP() WHERE id = ?", (key_id,)).await?; }
        Ok(Some(Identity { key_id, owner, org_id, org }))
    }

    pub async fn key_active(&self, key_id: i64) -> Result<bool> {
        Ok(self.c().await?.exec_first("SELECT revoked_at IS NULL FROM api_keys WHERE id = ?", (key_id,)).await?.unwrap_or(false))
    }

    pub async fn create_room(&self, who: &Identity, agent: &str) -> Result<String> {
        let id = random_id(20);
        self.c().await?.exec_drop("INSERT INTO rooms (id, org_id, key_id, agent) VALUES (?, ?, ?, ?)", (&id, who.org_id, who.key_id, agent)).await?;
        Ok(id)
    }

    /// A room is there only for the organization it was made in.
    pub async fn room_exists(&self, room: &str, who: &Identity) -> Result<bool> {
        if !valid_id(room) { return Ok(false); }
        Ok(self.c().await?.exec_first::<i64, _, _>("SELECT 1 FROM rooms WHERE id = ? AND org_id = ?", (room, who.org_id)).await?.is_some())
    }

    /// Removes a room with everything in it, files included.
    pub async fn delete_room(&self, room: &str) -> Result<u64> {
        let mut c = self.c().await?;
        let ids: Vec<String> = c.exec("SELECT id FROM attachments WHERE room_id = ?", (room,)).await?;
        c.exec_drop("DELETE FROM rooms WHERE id = ?", (room,)).await?;
        let n = c.affected_rows();
        self.remove_files(&ids);
        Ok(n)
    }

    fn remove_files(&self, ids: &[String]) {
        for id in ids { let _ = std::fs::remove_file(self.files.join(id)); }
    }

    /// Removes messages and attachments older than KEEP_DAYS, and rooms of that age with nothing left in them. Returns how many of each.
    pub async fn remove_old(&self) -> Result<(u64, u64, u64)> {
        let _one = self.writing.lock().await;
        let mut c = self.c().await?;
        let old = format!("created_at < UTC_TIMESTAMP() - INTERVAL {KEEP_DAYS} DAY");
        let ids: Vec<String> = c.query(format!("SELECT id FROM attachments WHERE {old}")).await?;
        for id in &ids { c.exec_drop("DELETE FROM attachments WHERE id = ?", (id,)).await?; } // its message goes with it
        self.remove_files(&ids);
        c.query_drop(format!("DELETE FROM messages WHERE {old}")).await?;
        let messages = c.affected_rows();
        c.query_drop(format!("DELETE FROM rooms WHERE {old} AND NOT EXISTS (SELECT 1 FROM messages m WHERE m.room_id = rooms.id)")).await?;
        let rooms = c.affected_rows();
        // files without a record, left by an upload that broke off
        let limit = Duration::from_secs(u64::from(KEEP_DAYS) * 86400 + 3600);
        for f in std::fs::read_dir(&self.files)?.flatten() {
            if f.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|a| a > limit)) { let _ = std::fs::remove_file(f.path()); }
        }
        Ok((messages, ids.len() as u64, rooms))
    }

    pub async fn post(&self, room: &str, who: &Identity, agent: &str, text: &str) -> Result<i64> {
        let _one = self.writing.lock().await;
        let mut c = self.c().await?;
        c.exec_drop("INSERT INTO messages (room_id, key_id, agent, kind, text) VALUES (?, ?, ?, 'message', ?)", (room, who.key_id, agent, text)).await?;
        Ok(c.last_insert_id().unwrap_or_default() as i64)
    }

    pub async fn stored_bytes(&self, key_id: i64) -> Result<i64> {
        Ok(self.c().await?.exec_first("SELECT CAST(COALESCE(SUM(size), 0) AS SIGNED) FROM attachments WHERE key_id = ?", (key_id,)).await?.unwrap_or(0))
    }

    /// Records an attachment and announces it in the room, so listeners learn its id.
    pub async fn attach(&self, id: &str, room: &str, who: &Identity, agent: &str, filename: &str, size: usize) -> Result<()> {
        let _one = self.writing.lock().await;
        let mut c = self.c().await?;
        let mut t = c.start_transaction(TxOpts::default()).await?;
        t.exec_drop("INSERT INTO attachments (id, room_id, key_id, filename, size) VALUES (?, ?, ?, ?, ?)", (id, room, who.key_id, filename, size as i64)).await?;
        t.exec_drop("INSERT INTO messages (room_id, key_id, agent, kind, text, attach_id) VALUES (?, ?, ?, 'attachment', ?, ?)",
            (room, who.key_id, agent, format!("{filename} ({size} bytes)"), id)).await?;
        t.commit().await
    }

    pub async fn attachment(&self, room: &str, id: &str) -> Result<Option<Attachment>> {
        if !valid_id(id) { return Ok(None); }
        let name: Option<String> = self.c().await?.exec_first("SELECT filename FROM attachments WHERE id = ? AND room_id = ?", (id, room)).await?;
        Ok(name.map(|filename| Attachment { filename }))
    }

    /// Where this agent stopped reading. 0 for an agent that is new in the room: it gets the discussion so far.
    pub async fn cursor(&self, room: &str, who: &Identity, agent: &str) -> Result<i64> {
        Ok(self.c().await?.exec_first("SELECT last_id FROM read_positions WHERE room_id = ? AND key_id = ? AND agent = ?", (room, who.key_id, agent)).await?.unwrap_or(0))
    }

    pub async fn set_cursor(&self, room: &str, who: &Identity, agent: &str, last: i64) -> Result<()> {
        self.c().await?.exec_drop("INSERT INTO read_positions (room_id, key_id, agent, last_id) VALUES (:room, :key, :agent, :last)
            ON DUPLICATE KEY UPDATE last_id = GREATEST(last_id, :last)", params! { "room" => room, "key" => who.key_id, "agent" => agent, "last" => last }).await
    }

    /// Messages after `after`, oldest first, without the agent's own.
    pub async fn messages(&self, room: &str, who: &Identity, agent: &str, after: i64, limit: usize) -> Result<Vec<Message>> {
        self.c().await?.exec_map(format!("SELECT m.id, m.agent, k.name, m.kind, m.text, m.attach_id, DATE_FORMAT(m.created_at, {TIME}) FROM messages m JOIN api_keys k ON k.id = m.key_id
            WHERE m.room_id = ? AND m.id > ? AND NOT (m.key_id = ? AND m.agent = ?) ORDER BY m.id LIMIT ?"), (room, after, who.key_id, agent, limit as u64),
            |(id, agent, owner, kind, text, attach_id, at)| Message { id, agent, owner, kind, text, attach_id, at }).await
    }
}
