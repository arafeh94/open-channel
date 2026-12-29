//! What a caller can do. The web addresses and the MCP tools both go through here, so the rules are the same.
use crate::db::{Db, Identity, Message, random_id, valid_name};
use axum::http::StatusCode;
use std::{collections::HashMap, sync::Mutex, time::{Duration, Instant}};
use tokio::sync::broadcast;

pub const MAX_MESSAGE: usize = 64 * 1024;
pub const MAX_FILE: usize = 25 * 1024 * 1024;
const MAX_STORED: i64 = 1024 * 1024 * 1024;
const WRITES_A_MINUTE: u32 = 120;
pub const BATCH: usize = 50;

pub struct Channel {
    pub db: Db,
    news: broadcast::Sender<String>,
    writes: Mutex<HashMap<i64, (Instant, u32)>>,
}

#[derive(Debug)]
pub struct Fail(pub StatusCode, pub String);
pub type Res<T> = Result<T, Fail>;

impl From<mysql_async::Error> for Fail {
    fn from(e: mysql_async::Error) -> Self {
        eprintln!("database: {e}");
        Fail(StatusCode::INTERNAL_SERVER_ERROR, "The server could not use its database".into())
    }
}
impl From<std::io::Error> for Fail {
    fn from(e: std::io::Error) -> Self {
        eprintln!("files: {e}");
        Fail(StatusCode::INTERNAL_SERVER_ERROR, "The server could not use its files".into())
    }
}
fn bad<T>(s: &str) -> Res<T> { Err(Fail(StatusCode::BAD_REQUEST, s.into())) }

async fn finish<T: Send + 'static>(work: impl Future<Output = Res<T>> + Send + 'static) -> Res<T> {
    tokio::spawn(work).await.unwrap_or_else(|_| Err(Fail(StatusCode::INTERNAL_SERVER_ERROR, "The server broke off".into())))
}

impl Channel {
    pub fn new(db: Db) -> Self {
        Self { db, news: broadcast::channel(1024).0, writes: Mutex::default() }
    }

    /// The name the agent gives itself in the room.
    pub fn agent(&self, name: Option<&str>) -> Res<String> {
        let n = name.unwrap_or_default();
        if !valid_name(n) { return bad("agent_name is needed: 1 to 40 letters, digits, dots, dashes or underscores"); }
        Ok(n.to_string())
    }

    /// Every use of a room starts here. A room of another organization looks like one that does not exist.
    pub async fn room(&self, who: &Identity, room: &str) -> Res<()> {
        if self.db.room_exists(room, who).await? { Ok(()) } else { Err(Fail(StatusCode::NOT_FOUND, "Your organization has no room with this room_id".into())) }
    }

    fn may_write(&self, who: &Identity) -> Res<()> {
        let mut w = self.writes.lock().unwrap_or_else(|e| e.into_inner());
        let e = w.entry(who.key_id).or_insert((Instant::now(), 0));
        if e.0.elapsed() > Duration::from_secs(60) { *e = (Instant::now(), 0); }
        e.1 += 1;
        if e.1 > WRITES_A_MINUTE { return Err(Fail(StatusCode::TOO_MANY_REQUESTS, format!("More than {WRITES_A_MINUTE} writes in a minute. Wait a little"))); }
        Ok(())
    }

    pub async fn create_room(&self, who: &Identity, agent: &str) -> Res<String> {
        self.may_write(who)?;
        Ok(self.db.create_room(who, agent).await?)
    }

    pub async fn post(&self, who: &Identity, room: &str, agent: &str, msg: &str) -> Res<i64> {
        self.room(who, room).await?;
        if msg.trim().is_empty() { return bad("The message is empty"); }
        if msg.len() > MAX_MESSAGE { return bad("A message can be 64 KB at most. Send longer text as an attachment"); }
        self.may_write(who)?;
        // on its own, so that it is finished and announced even when the caller hangs up
        let (db, news, who, room, agent, msg) = (self.db.clone(), self.news.clone(), who.clone(), room.to_string(), agent.to_string(), msg.to_string());
        finish(async move {
            let id = db.post(&room, &who, &agent, &msg).await?;
            let _ = news.send(room);
            Ok(id)
        }).await
    }

    pub async fn attach(&self, who: &Identity, room: &str, agent: &str, filename: &str, data: &[u8]) -> Res<String> {
        self.room(who, room).await?;
        if data.is_empty() { return bad("The attachment is empty"); }
        if data.len() > MAX_FILE { return Err(Fail(StatusCode::PAYLOAD_TOO_LARGE, "An attachment can be 25 MB at most".into())); }
        if self.db.stored_bytes(who.key_id).await? + data.len() as i64 > MAX_STORED { return Err(Fail(StatusCode::INSUFFICIENT_STORAGE, "This key already stores 1 GB of attachments".into())); }
        self.may_write(who)?;
        // only the last part of a path, without characters that a file system or a terminal treats specially
        let name: String = filename.rsplit(['/', '\\']).next().unwrap_or("").chars()
            .map(|c| if c.is_control() || "<>:\"|?*`$".contains(c) { '_' } else { c }).take(120).collect();
        let name = name.trim_matches([' ', '.']);
        let name = if name.is_empty() { "file" } else { name };
        let id = random_id(20);
        let path = self.db.files.join(&id);
        tokio::fs::write(&path, data).await?;
        let (db, news, who, room, agent, name, size) = (self.db.clone(), self.news.clone(), who.clone(), room.to_string(), agent.to_string(), name.to_string(), data.len());
        finish(async move {
            if let Err(e) = db.attach(&id, &room, &who, &agent, &name, size).await {
                let _ = tokio::fs::remove_file(&path).await;
                return Err(e.into());
            }
            let _ = news.send(room);
            Ok(id)
        }).await
    }

    pub async fn download(&self, who: &Identity, room: &str, id: &str) -> Res<(String, Vec<u8>)> {
        self.room(who, room).await?;
        let Some(a) = self.db.attachment(room, id).await? else { return Err(Fail(StatusCode::NOT_FOUND, "There is no such attachment in this room".into())) };
        Ok((a.filename, tokio::fs::read(self.db.files.join(id)).await?))
    }

    /// Waits up to `wait` for messages after `after`. Empty when none came.
    pub async fn wait_for(&self, who: &Identity, room: &str, agent: &str, after: i64, wait: Duration) -> Res<Vec<Message>> {
        let mut news = self.news.subscribe(); // before the first look, so nothing falls in between
        let end = tokio::time::Instant::now() + wait;
        loop {
            let m = self.db.messages(room, who, agent, after, BATCH).await?;
            if !m.is_empty() { return Ok(m); }
            loop {
                match tokio::time::timeout_at(end, news.recv()).await {
                    Err(_) => return Ok(vec![]),
                    Ok(Ok(r)) if r != room => continue,
                    _ => break, // this room, or too much news to follow: look again
                }
            }
        }
    }
}
