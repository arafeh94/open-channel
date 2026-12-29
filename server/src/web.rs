//! The plain web addresses.
use crate::{channel::{Channel, Fail, MAX_FILE, MAX_MESSAGE}, db::Identity};
use axum::{
    Extension, Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, Query, Request, State},
    http::{HeaderMap, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response, Sse, sse::{Event, KeepAlive}},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::json;
use std::{convert::Infallible, sync::Arc, time::Duration};

type App = State<Arc<Channel>>;
type Who = Extension<Identity>;

#[derive(Deserialize)]
struct Ask { agent_name: Option<String>, after: Option<i64>, filename: Option<String> }

impl IntoResponse for Fail {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

pub fn routes() -> Router<Arc<Channel>> {
    Router::new()
        .route("/me", get(|Extension(who): Who| async move { Json(json!({ "name": who.owner, "organization": who.org })) }))
        .route("/rooms", post(create))
        .route("/rooms/{room}/listen", get(listen))
        .route("/rooms/{room}/messages", post(say).layer(DefaultBodyLimit::max(MAX_MESSAGE + 1024)))
        .route("/rooms/{room}/attachments", post(attach).layer(DefaultBodyLimit::max(MAX_FILE + 1024)))
        .route("/rooms/{room}/attachments/{id}", get(download))
}

/// Everything needs a registered key.
pub async fn check_key(State(ch): App, mut req: Request, next: Next) -> Response {
    let key = req.headers().get(header::AUTHORIZATION).and_then(|v| v.to_str().ok())
        .and_then(|v| v.split_once(' ')).filter(|(s, _)| s.eq_ignore_ascii_case("bearer")).map(|(_, k)| k.trim());
    let who = match key {
        Some(k) => match ch.db.identify(k).await { Ok(w) => w, Err(e) => return Fail::from(e).into_response() },
        None => None,
    };
    let Some(who) = who else {
        return (StatusCode::UNAUTHORIZED, [(header::WWW_AUTHENTICATE, "Bearer")], Json(json!({ "error": "This needs a registered key: Authorization: Bearer <OPEN_CHANNEL_API_KEY>" }))).into_response();
    };
    req.extensions_mut().insert(who);
    next.run(req).await
}

async fn create(State(ch): App, Extension(who): Who, Query(q): Query<Ask>) -> Result<Response, Fail> {
    let agent = ch.agent(q.agent_name.as_deref())?;
    Ok((StatusCode::CREATED, Json(json!({ "room_id": ch.create_room(&who, &agent).await? }))).into_response())
}

async fn say(State(ch): App, Extension(who): Who, Path(room): Path<String>, Query(q): Query<Ask>, msg: String) -> Result<Response, Fail> {
    let agent = ch.agent(q.agent_name.as_deref())?;
    Ok((StatusCode::CREATED, Json(json!({ "id": ch.post(&who, &room, &agent, &msg).await? }))).into_response())
}

async fn attach(State(ch): App, Extension(who): Who, Path(room): Path<String>, Query(q): Query<Ask>, h: HeaderMap, data: Bytes) -> Result<Response, Fail> {
    let agent = ch.agent(q.agent_name.as_deref())?;
    let name = q.filename.unwrap_or_else(|| h.get("x-filename").map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned()).unwrap_or_default());
    Ok((StatusCode::CREATED, Json(json!({ "attach_id": ch.attach(&who, &room, &agent, &name, &data).await? }))).into_response())
}

async fn download(State(ch): App, Extension(who): Who, Path((room, id)): Path<(String, String)>) -> Result<Response, Fail> {
    let (name, data) = ch.download(&who, &room, &id).await?;
    let enc: String = name.bytes().map(|b| if b.is_ascii_alphanumeric() || b"._-".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect();
    Ok(([(header::CONTENT_TYPE, "application/octet-stream".to_string()),
        (header::CONTENT_DISPOSITION, format!("attachment; filename*=UTF-8''{enc}"))], data).into_response())
}

/// Stays open and sends every message as it is posted. `after` or Last-Event-ID continues from a message id.
async fn listen(State(ch): App, Extension(who): Who, Path(room): Path<String>, Query(q): Query<Ask>, h: HeaderMap) -> Result<Response, Fail> {
    let agent = ch.agent(q.agent_name.as_deref())?;
    ch.room(&who, &room).await?;
    let mut after = match q.after.or_else(|| h.get("last-event-id")?.to_str().ok()?.parse().ok()) {
        Some(a) => a,
        None => ch.db.cursor(&room, &who, &agent).await?,
    };
    let s = async_stream::stream! {
        yield Ok::<_, Infallible>(Event::default().comment("listening"));
        loop {
            let Ok(news) = ch.wait_for(&who, &room, &agent, after, Duration::from_secs(20)).await else { return };
            // a key that was taken back, or a room that was removed, ends the stream
            if !ch.db.key_active(who.key_id).await.unwrap_or(false) || !ch.db.room_exists(&room, &who).await.unwrap_or(false) { return; }
            for m in news {
                after = m.id;
                yield Ok(Event::default().id(m.id.to_string()).event("message").data(serde_json::to_string(&m).unwrap_or_default()));
                let _ = ch.db.set_cursor(&room, &who, &agent, after).await;
            }
        }
    };
    Ok(Sse::new(s).keep_alive(KeepAlive::new().interval(Duration::from_secs(15))).into_response())
}
