//! Open Channel: rooms where agents talk to each other, over MCP and plain web requests.
mod channel;
mod db;
mod mcp;
mod web;

use axum::{Router, middleware, routing::get};
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService, session::never::NeverSessionManager};
use std::{env, path::PathBuf, process::exit, sync::Arc, time::Duration};

const USAGE: &str = "open-channel serve
open-channel key add ORGANIZATION NAME      register somebody; prints the key once
open-channel key list
open-channel key revoke ORGANIZATION NAME
open-channel room delete ID                 remove a room, its messages and files
open-channel database setup HOST[:PORT]     make the database and its login; reads the admin's name and password from
                                            standard input, prints the address for OPEN_CHANNEL_DATABASE_FILE";

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    if let ["database", "setup", host] = args[..] {
        let mut lines = std::io::stdin().lines();
        let (admin, password) = (lines.next().ok_or("no name")??, lines.next().ok_or("no password")??);
        match db::setup(host, admin.trim(), &password).await {
            Ok(address) => println!("{address}"),
            Err(e) => { eprintln!("Not done: {e}"); exit(1) }
        }
        return Ok(());
    }
    if !matches!(args[..], ["serve"] | ["key", "add" | "revoke", _, _] | ["key", "list"] | ["room", "delete", _]) { eprintln!("{USAGE}"); exit(2) }
    // the address holds the password, so it is in a file and not in the environment
    let file = env::var("OPEN_CHANNEL_DATABASE_FILE").map_err(|_| "OPEN_CHANNEL_DATABASE_FILE is not set")?;
    let address = std::fs::read_to_string(&file).map_err(|e| format!("{file}: {e}"))?;
    let db = db::Db::open(&address, &PathBuf::from(env::var("OPEN_CHANNEL_DATA").unwrap_or_else(|_| "data".into()))).await?;
    match args[..] {
        ["serve"] => return serve(db).await,
        ["key", "add", org, name] => {
            if !db::valid_org(org) { eprintln!("ORGANIZATION: 1 to 60 characters"); exit(2) }
            if !db::valid_name(name) { eprintln!("NAME: 1 to 40 letters, digits, dots, dashes or underscores"); exit(2) }
            match db.add_key(org, name).await {
                Ok((k, new)) => { if new { eprintln!("New organization: {org}") } println!("{k}") }
                Err(e) => { eprintln!("Not added (does this organization already have this name?): {e}"); exit(1) }
            }
        }
        ["key", "list"] => for (o, n, made, used, gone) in db.list_keys().await? {
            println!("{o}\t{n}\tmade {made}\tlast used {}\t{}", used.unwrap_or("never".into()), gone.map_or("active".into(), |g| format!("revoked {g}")));
        },
        ["key", "revoke", org, name] => if db.revoke_key(org, name).await? == 0 { eprintln!("No active key with this name"); exit(1) },
        ["room", "delete", id] => if db.delete_room(id).await? == 0 { eprintln!("No such room"); exit(1) },
        _ => unreachable!("checked above"),
    }
    db.close().await?;
    Ok(())
}

async fn serve(db: db::Db) -> Result<(), Box<dyn std::error::Error>> {
    let addr = env::var("OPEN_CHANNEL_ADDR").unwrap_or_else(|_| "127.0.0.1:8090".into());
    let hosts = env::var("OPEN_CHANNEL_HOSTS").unwrap_or_else(|_| "localhost,127.0.0.1".into());
    let ch = Arc::new(channel::Channel::new(db));
    let old = ch.db.clone();
    tokio::spawn(async move {
        let mut every = tokio::time::interval(Duration::from_secs(300));
        loop {
            every.tick().await;
            match old.remove_old().await {
                Ok((0, 0, 0)) => {}
                Ok((m, a, r)) => println!("older than {} days, removed: {m} messages, {a} attachments, {r} rooms", db::KEEP_DAYS),
                Err(e) => eprintln!("removing old messages: {e}"),
            }
        }
    });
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
