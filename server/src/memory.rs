//! Auto-saved memories and the Memory tab.
//!
//! Once a chat has gone quiet for `MEMORY_DIGEST_MINUTES` (30 by default, `0` turns it off), the digester sends the
//! messages added since its last look to the workspace (`POST /memory/digest`, `../workspace/sidecar/digest.py`),
//! where a cheap model saves what is worth keeping to the memory folder. `memory_digests` records how far each chat
//! has been read, so a chat is only read again once it has new messages, and a failed read waits for the chat to
//! change rather than being retried. Only chats from the page are read: Discord chats need a trusted user's approval
//! for memory, and a scheduled job's chat repeats its own prompt. Chats last changed more than a week ago are left
//! alone, so turning this on doesn't read the whole history at once.
//!
//! `/api/memory` passes the Memory tab's calls on to the workspace, which owns the memory folder, and adds the
//! digester's settings and its latest results.
use super::chats::{self, now_ms};
use super::request::strip_tools;
use super::store::Store;
use super::workspace::Workspace;
use super::env_var;
use rocket::data::{Data, ToByteUnit};
use rocket::http::Status;
use rocket::response::content::RawJson;
use rocket::State;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

const DEFAULT_IDLE_MINUTES: i64 = 30;
const LOOKBACK_MS: i64 = 7 * 24 * 60 * 60 * 1000;
const TICK: Duration = Duration::from_secs(60);
/// At most this many chats are read per minute, one after another.
const PER_TICK: usize = 5;
/// Messages before the new part, sent so the model can follow the conversation.
const CONTEXT_MESSAGES: usize = 2;
const RECENT: i64 = 20;
const DIGEST_TIMEOUT: Duration = Duration::from_secs(300);
const MAX_NAME: usize = 64;
const MAX_BODY_KIB: usize = 64;

/// How long a chat must be quiet before it is read, in milliseconds; `None` when auto-saving is off.
pub fn idle_from_env() -> Result<Option<i64>, String> {
    let Some(value) = env_var("MEMORY_DIGEST_MINUTES") else { return Ok(Some(DEFAULT_IDLE_MINUTES * 60_000)) };
    let value = value.trim().to_lowercase();
    if matches!(value.as_str(), "off" | "0" | "false" | "no") {
        return Ok(None);
    }
    match value.parse::<i64>() {
        Ok(minutes) if (1..=7 * 24 * 60).contains(&minutes) => Ok(Some(minutes * 60_000)),
        _ => Err(format!("MEMORY_DIGEST_MINUTES must be a number of minutes from 1 to 10080, or 0 to turn it off, not {value:?}")),
    }
}

#[derive(Clone)]
pub struct MemoryTab {
    store: Option<Arc<Store>>,
    idle: Option<i64>,
}

impl MemoryTab {
    pub fn new(store: Option<Arc<Store>>, idle: Option<i64>) -> Self {
        Self { store, idle }
    }
}

/// One chat to read: where its new part starts and the body for the workspace (`None` when the new part has no
/// message from the user, so there is nothing to read and the chat is just marked as seen).
#[derive(Debug)]
pub struct Pending {
    pub chat_id: String,
    pub updated: i64,
    pub count: i64,
    pub body: Option<Value>,
}

/// The chat that has waited longest among those quiet for `idle` with something new since they were last read.
pub fn next_pending(conn: &Connection, now: i64, idle: i64) -> rusqlite::Result<Option<Pending>> {
    let found = conn
        .query_row(
            "SELECT c.id, c.updated, COALESCE(d.seq, 0) FROM chats c LEFT JOIN memory_digests d ON d.chat_id = c.id
             WHERE c.source = 'jammy' AND c.updated <= ?1 AND c.updated >= ?2 AND (d.chat_id IS NULL OR c.updated > d.updated)
             ORDER BY c.updated LIMIT 1",
            params![now - idle, now - LOOKBACK_MS],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?)),
        )
        .optional()?;
    let Some((chat_id, updated, seq)) = found else { return Ok(None) };
    let Some(chat) = chats::load(conn, &chat_id)? else { return Ok(None) };
    let messages = chat["messages"].as_array().cloned().unwrap_or_default();
    let count = messages.len() as i64;
    Ok(Some(Pending { body: body(&chat, &messages, seq.clamp(0, count) as usize), chat_id, updated, count }))
}

fn message_text(m: &Value) -> String {
    let content = m["content"].as_str().unwrap_or_default();
    if m["role"] == "user" { content.trim().to_owned() } else { strip_tools(content) }
}

/// What the workspace gets: the chat's title, whether the router ever sent it to its private route, and its messages
/// from `from` on (with a couple before them marked `earlier`) as `{role, text}`. Tool output is left out.
fn body(chat: &Value, messages: &[Value], from: usize) -> Option<Value> {
    let fresh: Vec<Value> = messages[from..]
        .iter()
        .filter(|m| m["role"] == "user" || m["role"] == "assistant")
        .map(|m| json!({ "role": m["role"], "text": message_text(m) }))
        .filter(|m| !m["text"].as_str().unwrap_or_default().is_empty())
        .collect();
    if !fresh.iter().any(|m| m["role"] == "user") {
        return None;
    }
    let earlier = messages[..from]
        .iter()
        .rev()
        .filter(|m| m["role"] == "user" || m["role"] == "assistant")
        .map(|m| json!({ "role": m["role"], "text": message_text(m), "earlier": true }))
        .filter(|m| !m["text"].as_str().unwrap_or_default().is_empty())
        .take(CONTEXT_MESSAGES)
        .collect::<Vec<_>>();
    let private = messages.iter().any(|m| m["routed"]["route"] == "private");
    let listed: Vec<Value> = earlier.into_iter().rev().chain(fresh).collect();
    Some(json!({ "chat_id": chat["id"], "title": chat["title"], "private": private, "messages": listed }))
}

/// What came of reading a chat.
pub enum Outcome {
    /// Nothing new from the user: the chat is marked as read up to here without a model call.
    Skipped,
    /// The workspace's answer: `saved` (and maybe `error` when it failed part way), `note` and `model`.
    Done(Value),
    /// The workspace or the provider failed: shown in the Memory tab, and the chat waits until it changes again.
    Failed(String, Option<String>),
}

pub fn record(conn: &Connection, pending: &Pending, outcome: &Outcome, now: i64) -> rusqlite::Result<()> {
    let (seq, saved, note, model, error) = match outcome {
        Outcome::Skipped => {
            // Only how far the chat was read changes; the last read's result stays in the Memory tab.
            conn.execute(
                "INSERT INTO memory_digests (chat_id, seq, updated, at) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(chat_id) DO UPDATE SET seq = ?2, updated = ?3",
                params![pending.chat_id, pending.count, pending.updated, now],
            )?;
            return Ok(());
        }
        Outcome::Done(answer) => (
            Some(pending.count),
            answer["saved"].as_array().map(|list| json!(list)).unwrap_or(json!([])),
            answer["note"].as_str().unwrap_or_default().chars().take(300).collect(),
            answer["model"].as_str().map(str::to_owned),
            answer["error"].as_str().map(|e| e.chars().take(2000).collect::<String>()),
        ),
        // The messages stay unread, so the next look (after the chat changes) reads them too.
        Outcome::Failed(error, model) => (None, json!([]), String::new(), model.clone(), Some(error.chars().take(2000).collect())),
    };
    conn.execute(
        "INSERT INTO memory_digests (chat_id, seq, updated, at, saved, note, model, error) VALUES (?1, COALESCE(?2, 0), ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(chat_id) DO UPDATE SET seq = COALESCE(?2, seq), updated = ?3, at = ?4, saved = ?5, note = ?6, model = ?7, error = ?8",
        params![pending.chat_id, seq, pending.updated, now, saved.to_string(), note, model, error],
    )?;
    Ok(())
}

async fn digest(workspace: &Workspace, body: &Value) -> Result<Outcome, String> {
    let (status, text) = workspace
        .call(reqwest::Method::POST, "/memory/digest", Some(workspace.privacy().apply(body.to_string().into_bytes())), DIGEST_TIMEOUT)
        .await?;
    let value: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    Ok(match status {
        200 => Outcome::Done(value),
        _ => Outcome::Failed(
            value["error"].as_str().map(str::to_owned).unwrap_or_else(|| format!("The workspace returned {status}: {}", text.chars().take(400).collect::<String>())),
            value["model"].as_str().map(str::to_owned),
        ),
    })
}

async fn blocking<T: Send + 'static>(store: &Arc<Store>, f: impl FnOnce(&Connection) -> rusqlite::Result<T> + Send + 'static) -> Option<T> {
    let store = store.clone();
    match rocket::tokio::task::spawn_blocking(move || f(&store.conn())).await {
        Ok(Ok(value)) => Some(value),
        Ok(Err(e)) => {
            eprintln!("jammy: auto-saved memories: database error: {e}");
            None
        }
        Err(_) => None,
    }
}

/// Reads up to PER_TICK quiet chats. Stops early when the workspace can't be reached (it may be restarting), without
/// marking the chat, so it is read on a later tick.
pub async fn sweep(store: &Arc<Store>, workspace: &Workspace, idle: i64) {
    for _ in 0..PER_TICK {
        let Some(Some(pending)) = blocking(store, move |conn| next_pending(conn, now_ms(), idle)).await else { return };
        let outcome = match &pending.body {
            None => Outcome::Skipped,
            Some(body) => match digest(workspace, body).await {
                Ok(outcome) => outcome,
                Err(unreachable) => {
                    eprintln!("jammy: auto-saved memories: {unreachable}");
                    return;
                }
            },
        };
        match &outcome {
            Outcome::Done(answer) => {
                let names: Vec<&str> = answer["saved"].as_array().into_iter().flatten().filter_map(|s| s["name"].as_str()).collect();
                if !names.is_empty() {
                    println!("jammy: auto-saved memories from chat {}: {}", pending.chat_id, names.join(", "));
                }
            }
            Outcome::Failed(error, _) => eprintln!("jammy: auto-saved memories: chat {} failed: {error}", pending.chat_id),
            Outcome::Skipped => {}
        }
        blocking(store, move |conn| record(conn, &pending, &outcome, now_ms())).await;
    }
}

pub fn run_digester(store: Arc<Store>, workspace: Arc<Workspace>, idle: i64) {
    rocket::tokio::spawn(async move {
        let mut ticks = rocket::tokio::time::interval(TICK);
        ticks.set_missed_tick_behavior(rocket::tokio::time::MissedTickBehavior::Delay);
        loop {
            ticks.tick().await;
            sweep(&store, &workspace, idle).await;
        }
    });
}

/// The latest reads that saved something or failed, newest first, for the Memory tab.
pub fn recent(conn: &Connection) -> rusqlite::Result<Vec<Value>> {
    let mut statement = conn.prepare(
        "SELECT d.chat_id, c.title, d.at, d.saved, d.note, d.model, d.error FROM memory_digests d JOIN chats c ON c.id = d.chat_id
         WHERE d.saved != '[]' OR d.error IS NOT NULL ORDER BY d.at DESC LIMIT ?1",
    )?;
    let rows = statement.query_map([RECENT], |r| {
        Ok(json!({
            "chat_id": r.get::<_, String>(0)?,
            "title": r.get::<_, String>(1)?,
            "at": r.get::<_, i64>(2)?,
            "saved": serde_json::from_str::<Value>(&r.get::<_, String>(3)?).unwrap_or(json!([])),
            "note": r.get::<_, String>(4)?,
            "model": r.get::<_, Option<String>>(5)?,
            "error": r.get::<_, Option<String>>(6)?,
        }))
    })?;
    rows.collect()
}

fn valid_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    !bytes.is_empty()
        && name.len() <= MAX_NAME
        && bytes[0].is_ascii_alphanumeric()
        && bytes.iter().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

type Answer = Result<RawJson<String>, (Status, String)>;

fn workspace_of(workspace: &State<Option<Arc<Workspace>>>) -> Result<&Arc<Workspace>, (Status, String)> {
    workspace.inner().as_ref().ok_or((Status::ServiceUnavailable, "No backend is configured.".to_owned()))
}

fn passed_on((status, text): (u16, String)) -> Answer {
    match status {
        200 => Ok(RawJson(text)),
        204 => Ok(RawJson("{}".into())),
        400 | 404 => Err((Status::from_code(status).unwrap_or(Status::BadRequest), text.chars().take(400).collect())),
        _ => Err((Status::BadGateway, format!("The workspace returned {status}: {}", text.chars().take(400).collect::<String>()))),
    }
}

/// Every memory (name, description, size, modified, `auto` when a quiet chat's summary saved it), the model that reads
/// quiet chats, whether that is on and after how long, and the latest reads.
#[get("/")]
pub async fn list(tab: &State<MemoryTab>, workspace: &State<Option<Arc<Workspace>>>) -> Answer {
    let workspace = workspace_of(workspace)?;
    let (status, text) = workspace.call(reqwest::Method::GET, "/memory", None, Duration::from_secs(15)).await.map_err(|e| (Status::BadGateway, e))?;
    let mut value: Value = match passed_on((status, text)) {
        Ok(RawJson(text)) => serde_json::from_str(&text).map_err(|_| (Status::BadGateway, "The workspace sent an answer Jammy can't read.".to_owned()))?,
        Err(e) => return Err(e),
    };
    value["auto"] = json!({ "enabled": tab.idle.is_some() && tab.store.is_some(), "idle_minutes": tab.idle.map(|ms| ms / 60_000) });
    let recent = match &tab.store {
        Some(store) => blocking(store, recent).await.unwrap_or_default(),
        None => Vec::new(),
    };
    value["recent"] = json!(recent);
    Ok(RawJson(value.to_string()))
}

#[get("/<name>")]
pub async fn read(name: &str, workspace: &State<Option<Arc<Workspace>>>) -> Answer {
    if !valid_name(name) {
        return Err((Status::NotFound, "There is no memory with that name.".into()));
    }
    let workspace = workspace_of(workspace)?;
    passed_on(workspace.call(reqwest::Method::GET, &format!("/memory/{name}"), None, Duration::from_secs(15)).await.map_err(|e| (Status::BadGateway, e))?)
}

/// Saves `{description, content}` under `name`. A memory edited here is no longer marked as auto-saved.
#[put("/<name>", data = "<data>")]
pub async fn write(name: &str, data: Data<'_>, workspace: &State<Option<Arc<Workspace>>>) -> Answer {
    if !valid_name(name) {
        return Err((Status::BadRequest, "A memory name is lowercase letters, digits and dashes, up to 64 characters.".into()));
    }
    let workspace = workspace_of(workspace)?;
    let body = data.open(MAX_BODY_KIB.kibibytes()).into_bytes().await.map_err(|_| (Status::BadRequest, "Unreadable request.".to_owned()))?;
    if !body.is_complete() {
        return Err((Status::PayloadTooLarge, "That memory is too long.".into()));
    }
    let given: Value = serde_json::from_slice(&body).map_err(|_| (Status::BadRequest, "The body must be JSON.".to_owned()))?;
    let clean = json!({ "description": given["description"], "content": given["content"] });
    passed_on(
        workspace
            .call(reqwest::Method::PUT, &format!("/memory/{name}"), Some(clean.to_string().into_bytes()), Duration::from_secs(15))
            .await
            .map_err(|e| (Status::BadGateway, e))?,
    )
}

#[delete("/<name>")]
pub async fn remove(name: &str, workspace: &State<Option<Arc<Workspace>>>) -> Answer {
    if !valid_name(name) {
        return Err((Status::NotFound, "There is no memory with that name.".into()));
    }
    let workspace = workspace_of(workspace)?;
    passed_on(workspace.call(reqwest::Method::DELETE, &format!("/memory/{name}"), None, Duration::from_secs(15)).await.map_err(|e| (Status::BadGateway, e))?)
}

#[cfg(test)]
mod tests;
