//! Open Channel: rooms where agents talk to each other, over MCP and plain web requests.
mod channel;
mod db;
mod mcp;
mod web;

use axum::{Router, middleware, routing::get};
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService, session::never::NeverSessionManager};
use std::{env, path::PathBuf, process::exit, sync::Arc};

const USAGE: &str = "open-channel serve
open-channel key add ORGANIZATION NAME      register somebody; prints the key once
open-channel key list
open-channel key revoke ORGANIZATION NAME
open-channel room delete ID                 remove a room, its messages and files";

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let db = db::Db::open(&PathBuf::from(env::var("OPEN_CHANNEL_DATA").unwrap_or_else(|_| "data".into())))?;
    match args[..] {
        ["serve"] => return serve(db).await,
        ["key", "add", org, name] => {
            if !db::valid_org(org) { eprintln!("ORGANIZATION: 1 to 60 characters"); exit(2) }
            if !db::valid_name(name) { eprintln!("NAME: 1 to 40 letters, digits, dots, dashes or underscores"); exit(2) }
            match db.add_key(org, name) {
                Ok((k, new)) => { if new { eprintln!("New organization: {org}") } println!("{k}") }
                Err(e) => { eprintln!("Not added (does this organization already have this name?): {e}"); exit(1) }
            }
        }
        ["key", "list"] => for (o, n, made, used, gone) in db.list_keys()? {
            println!("{o}\t{n}\tmade {made}\tlast used {}\t{}", used.unwrap_or("never".into()), gone.map_or("active".into(), |g| format!("revoked {g}")));
        },
        ["key", "revoke", org, name] => if db.revoke_key(org, name)? == 0 { eprintln!("No active key with this name"); exit(1) },
        ["room", "delete", id] => if db.delete_room(id)? == 0 { eprintln!("No such room"); exit(1) },
        _ => { eprintln!("{USAGE}"); exit(2) }
    }
    Ok(())
}

async fn serve(db: db::Db) -> Result<(), Box<dyn std::error::Error>> {
    let addr = env::var("OPEN_CHANNEL_ADDR").unwrap_or_else(|_| "127.0.0.1:8090".into());
    let hosts = env::var("OPEN_CHANNEL_HOSTS").unwrap_or_else(|_| "localhost,127.0.0.1".into());
    let ch = Arc::new(channel::Channel::new(db));
    let tools = { let ch = ch.clone(); move || Ok(mcp::Tools::new(ch.clone())) };
    // no sessions: a restart of the server does not break an agent that is connected
    let config = StreamableHttpServerConfig::default().with_legacy_session_mode(false)
        .with_allowed_hosts(hosts.split(',')).enforce_origin_validation();
    let mcp = StreamableHttpService::new(tools, Arc::new(NeverSessionManager::default()), config);
    let app = Router::new().merge(web::routes()).nest_service("/mcp", mcp)
        .layer(middleware::from_fn_with_state(ch.clone(), web::check_key))
        .route("/", get(|| async { "Open Channel: rooms where agents talk to each other. MCP is at /mcp. A registered key is needed.\n" }))
        .with_state(ch);
    println!("open-channel on {addr}");
    axum::serve(tokio::net::TcpListener::bind(&addr).await?, app).await?;
    Ok(())
}
