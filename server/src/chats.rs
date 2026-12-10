//! Chats stored by the server: the page, scheduled jobs and finished replies all read and write them here.
//!
//! A chat is sent and received in the page's own shape (`{id, title, created, updated, source, pinned, messages}`,
//! times in milliseconds). Fields the server doesn't know about are kept in a `meta` JSON column, so the page can add
//! per-message details (reasoning, tool timings, outputs…) without a migration.

use super::jobs::{fail, reply, JsonResponse};
use super::store::Store;
use super::{random_id, valid_token};
use rocket::data::{Data, ToByteUnit};
use rocket::http::Status;
use rocket::response::content::{RawJson, RawText};
use rocket::State;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Map, Value};
use std::sync::Arc;

const MAX_CHAT_MIB: usize = 16;
const MAX_ATTACHMENT: usize = 6 * 1024 * 1024;
const MAX_TITLE: usize = 255;
/// An attachment nothing refers to is kept this long, so a draft that hasn't been sent yet keeps its files.
const ORPHAN_GRACE_MS: i64 = 7 * 24 * 3600 * 1000;
const SOURCES: &[&str] = &["jammy", "scheduled", "discord"];

pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// The ids the page makes for chats and messages (`uid()`), and the 32-hex ids the server makes.
pub fn valid_id(id: &str) -> bool {
    (1..=128).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'-'))
}

fn next_rev(conn: &Connection) -> rusqlite::Result<i64> {
    let rev = current_rev(conn)? + 1;
    conn.execute(
        "INSERT INTO settings (key, value) VALUES ('chat_rev', ?1) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        [rev.to_string()],
    )?;
    Ok(rev)
}

fn current_rev(conn: &Connection) -> rusqlite::Result<i64> {
    let value: Option<String> = conn.query_row("SELECT value FROM settings WHERE key = 'chat_rev'", [], |r| r.get(0)).optional()?;
    Ok(value.and_then(|v| v.parse().ok()).unwrap_or(0))
}

fn object(text: &str) -> Map<String, Value> {
    serde_json::from_str(text).unwrap_or_default()
}

pub fn load(conn: &Connection, id: &str) -> rusqlite::Result<Option<Value>> {
    let row = conn
        .query_row(
            "SELECT title, created, updated, source, pinned, rev, meta FROM chats WHERE id = ?1",
            [id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, bool>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, String>(6)?,
                ))
            },
        )
        .optional()?;
    let Some((title, created, updated, source, pinned, rev, meta)) = row else { return Ok(None) };
    let mut statement = conn.prepare("SELECT id, role, content, refs, meta, created FROM messages WHERE chat_id = ?1 ORDER BY seq")?;
    let messages = statement
        .query_map([id], |r| {
            let mut message = object(&r.get::<_, String>(4)?);
            message.insert("id".into(), json!(r.get::<_, String>(0)?));
            message.insert("role".into(), json!(r.get::<_, String>(1)?));
            message.insert("content".into(), json!(r.get::<_, String>(2)?));
            message.insert("t".into(), json!(r.get::<_, i64>(5)?));
            if let Some(refs) = r.get::<_, Option<String>>(3)?.and_then(|refs| serde_json::from_str::<Value>(&refs).ok()) {
                message.insert("refs".into(), refs);
            }
            Ok(Value::Object(message))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut chat = object(&meta);
    for (key, value) in [
        ("id", json!(id)),
        ("title", json!(title)),
        ("created", json!(created)),
        ("updated", json!(updated)),
        ("source", json!(source)),
        ("pinned", json!(pinned)),
        ("rev", json!(rev)),
        ("messages", json!(messages)),
    ] {
        chat.insert(key.into(), value);
    }
    Ok(Some(Value::Object(chat)))
}

/// Every chat id, and the chats written after revision `since`, with the newest revision.
pub fn list(conn: &Connection, since: i64) -> rusqlite::Result<Value> {
    let rev = current_rev(conn)?;
    let ids = conn.prepare("SELECT id FROM chats ORDER BY updated DESC")?.query_map([], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
    let changed = conn
        .prepare("SELECT id FROM chats WHERE rev > ?1 ORDER BY updated DESC")?
        .query_map([since], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut chats = Vec::with_capacity(changed.len());
    for id in changed {
        chats.extend(load(conn, &id)?);
    }
    Ok(json!({ "rev": rev, "ids": ids, "chats": chats }))
}

#[derive(Debug)]
pub enum PutError {
    /// The chat changed since the writer read it; here is the stored copy.
    Conflict(Value),
    /// The writer edited a chat that has since been deleted.
    Gone,
    Invalid(String),
    Db(rusqlite::Error),
}

impl From<rusqlite::Error> for PutError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Db(e)
    }
}

struct Row {
    id: String,
    role: String,
    content: String,
    refs: Option<String>,
    meta: String,
    created: i64,
}

fn number(value: Option<&Value>, default: i64) -> i64 {
    value.and_then(Value::as_f64).filter(|n| n.is_finite()).map_or(default, |n| n as i64)
}

fn message_row(value: &Value, now: i64) -> Result<Row, String> {
    let Value::Object(fields) = value else { return Err("Each message must be an object.".into()) };
    let mut meta = fields.clone();
    let id = match meta.remove("id") {
        Some(Value::String(id)) if valid_id(&id) => id,
        _ => return Err("A message has a missing or invalid id.".into()),
    };
    let role = match meta.remove("role") {
        Some(Value::String(role)) if role == "user" || role == "assistant" => role,
        _ => return Err("A message's role must be user or assistant.".into()),
    };
    let content = match meta.remove("content") {
        Some(Value::String(content)) => content,
        None | Some(Value::Null) => String::new(),
        Some(_) => return Err("A message's content must be text.".into()),
    };
    let created = number(meta.remove("t").as_ref(), now);
    let refs = match meta.remove("refs") {
        None | Some(Value::Null) => None,
        Some(refs @ Value::Array(_)) => Some(refs.to_string()),
        Some(_) => return Err("A message's refs must be a list.".into()),
    };
    Ok(Row { id, role, content, refs, meta: Value::Object(meta).to_string(), created })
}

struct ChatFields {
    title: String,
    created: i64,
    updated: i64,
    source: String,
    pinned: bool,
    meta: String,
    messages: Vec<Row>,
}

fn chat_fields(id: &str, chat: &Value) -> Result<ChatFields, String> {
    let Value::Object(fields) = chat else { return Err("The chat must be a JSON object.".into()) };
    let mut meta = fields.clone();
    if meta.remove("id").is_some_and(|given| given != id) {
        return Err("The chat's id doesn't match the address.".into());
    }
    meta.remove("rev");
    let now = now_ms();
    let title: String = match meta.remove("title") {
        Some(Value::String(title)) => title.chars().take(MAX_TITLE).collect(),
        _ => String::new(),
    };
    let source = match meta.remove("source") {
        Some(Value::String(source)) if SOURCES.contains(&source.as_str()) => source,
        None | Some(Value::Null) => "jammy".into(),
        Some(_) => return Err("The chat's source isn't one Jammy knows.".into()),
    };
    let messages = match meta.remove("messages") {
        Some(Value::Array(messages)) => messages.iter().map(|m| message_row(m, now)).collect::<Result<Vec<_>, _>>()?,
        None => Vec::new(),
        Some(_) => return Err("messages must be a list.".into()),
    };
    let mut seen = std::collections::HashSet::new();
    if !messages.iter().all(|m| seen.insert(m.id.as_str())) {
        return Err("Two messages in the chat have the same id.".into());
    }
    Ok(ChatFields {
        title: if title.trim().is_empty() { "New chat".into() } else { title },
        created: number(meta.remove("created").as_ref(), now),
        updated: number(meta.remove("updated").as_ref(), now),
        source,
        pinned: meta.remove("pinned").and_then(|p| p.as_bool()).unwrap_or(false),
        meta: Value::Object(meta).to_string(),
        messages,
    })
}

fn insert_messages(conn: &Connection, chat_id: &str, first_seq: i64, messages: &[Row]) -> rusqlite::Result<()> {
    let mut insert = conn.prepare("INSERT INTO messages (chat_id, seq, id, role, content, refs, meta, created) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)")?;
    for (offset, m) in messages.iter().enumerate() {
        insert.execute(params![chat_id, first_seq + offset as i64, m.id, m.role, m.content, m.refs, m.meta, m.created])?;
    }
    Ok(())
}

/// Store the whole chat. `base` is the revision the writer last read (`None` for a new chat); a chat that changed
/// since is not overwritten.
pub fn put(conn: &mut Connection, id: &str, chat: &Value, base: Option<i64>) -> Result<i64, PutError> {
    if !valid_id(id) {
        return Err(PutError::Invalid("That isn't a valid chat id.".into()));
    }
    let fields = chat_fields(id, chat).map_err(PutError::Invalid)?;
    let tx = conn.transaction()?;
    let stored: Option<i64> = tx.query_row("SELECT rev FROM chats WHERE id = ?1", [id], |r| r.get(0)).optional()?;
    match (stored, base) {
        (None, None) => {}
        (Some(rev), Some(base)) if rev == base => {}
        (None, Some(_)) => return Err(PutError::Gone),
        (Some(_), _) => return Err(PutError::Conflict(load(&tx, id)?.unwrap_or(Value::Null))),
    }
    let rev = next_rev(&tx)?;
    tx.execute(
        "INSERT INTO chats (id, title, created, updated, source, pinned, rev, meta) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(id) DO UPDATE SET title = excluded.title, created = excluded.created, updated = excluded.updated,
           source = excluded.source, pinned = excluded.pinned, rev = excluded.rev, meta = excluded.meta",
        params![id, fields.title, fields.created, fields.updated, fields.source, fields.pinned, rev, fields.meta],
    )?;
    tx.execute("DELETE FROM messages WHERE chat_id = ?1", [id])?;
    insert_messages(&tx, id, 0, &fields.messages)?;
    tx.commit()?;
    Ok(rev)
}

pub fn delete(conn: &Connection, id: &str) -> rusqlite::Result<bool> {
    let gone = conn.execute("DELETE FROM chats WHERE id = ?1", [id])? > 0;
    if gone {
        next_rev(conn)?;
        sweep_attachments(conn, now_ms())?;
    }
    Ok(gone)
}

fn mark_unread(conn: &Connection, chat_id: &str, now: i64) -> rusqlite::Result<()> {
    let meta: String = conn.query_row("SELECT meta FROM chats WHERE id = ?1", [chat_id], |r| r.get(0))?;
    let mut meta = object(&meta);
    meta.insert("unreadReply".into(), json!(true));
    let rev = next_rev(conn)?;
    conn.execute(
        "UPDATE chats SET updated = ?2, rev = ?3, meta = ?4 WHERE id = ?1",
        params![chat_id, now, rev, Value::Object(meta).to_string()],
    )?;
    Ok(())
}

/// Add messages to the end of a chat, creating it (with this title and source) if `chat_id` is unset or was deleted.
/// Returns the chat's id. Scheduled jobs use this.
pub fn append(conn: &mut Connection, chat_id: Option<&str>, title: &str, source: &str, messages: &[Value]) -> Result<String, PutError> {
    let now = now_ms();
    let rows = messages.iter().map(|m| message_row(m, now)).collect::<Result<Vec<_>, _>>().map_err(PutError::Invalid)?;
    let tx = conn.transaction()?;
    let existing = match chat_id {
        Some(id) => tx.query_row("SELECT id FROM chats WHERE id = ?1", [id], |r| r.get::<_, String>(0)).optional()?,
        None => None,
    };
    let id = match existing {
        Some(id) => id,
        None => {
            let id = random_id();
            let title: String = title.chars().take(MAX_TITLE).collect();
            tx.execute(
                "INSERT INTO chats (id, title, created, updated, source, rev) VALUES (?1, ?2, ?3, ?3, ?4, 0)",
                params![id, title, now, source],
            )?;
            id
        }
    };
    let next: i64 = tx.query_row("SELECT COALESCE(MAX(seq), -1) + 1 FROM messages WHERE chat_id = ?1", [&id], |r| r.get(0))?;
    insert_messages(&tx, &id, next, &rows)?;
    mark_unread(&tx, &id, now)?;
    tx.commit()?;
    Ok(id)
}

/// Write a finished reply into its message, unless the page already did (the stored message no longer carries the
/// reply's id). `build` gets the message's start time and returns its content and the fields to set.
pub fn finish_reply(
    conn: &mut Connection,
    chat_id: &str,
    message_id: &str,
    reply_id: &str,
    build: impl FnOnce(i64) -> (String, Map<String, Value>),
) -> rusqlite::Result<bool> {
    let tx = conn.transaction()?;
    let row = tx
        .query_row(
            "SELECT seq, meta, created FROM messages WHERE chat_id = ?1 AND id = ?2 AND role = 'assistant'",
            params![chat_id, message_id],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?)),
        )
        .optional()?;
    let Some((seq, meta, started)) = row else { return Ok(false) };
    let mut meta = object(&meta);
    if meta.get("reply").and_then(Value::as_str) != Some(reply_id) {
        return Ok(false);
    }
    meta.remove("reply");
    let (content, fields) = build(started);
    meta.extend(fields);
    tx.execute(
        "UPDATE messages SET content = ?3, meta = ?4 WHERE chat_id = ?1 AND seq = ?2",
        params![chat_id, seq, content, Value::Object(meta).to_string()],
    )?;
    mark_unread(&tx, chat_id, now_ms())?;
    tx.commit()?;
    Ok(true)
}

pub enum Saved {
    Created,
    Same,
    Different,
}

pub fn put_attachment(conn: &Connection, key: &str, data: &str) -> rusqlite::Result<Saved> {
    let stored: Option<String> = conn.query_row("SELECT data FROM attachments WHERE id = ?1", [key], |r| r.get(0)).optional()?;
    Ok(match stored {
        Some(stored) if stored == data => Saved::Same,
        Some(_) => Saved::Different,
        None => {
            conn.execute("INSERT INTO attachments (id, data, created) VALUES (?1, ?2, ?3)", params![key, data, now_ms()])?;
            Saved::Created
        }
    })
}

pub fn get_attachment(conn: &Connection, key: &str) -> rusqlite::Result<Option<String>> {
    conn.query_row("SELECT data FROM attachments WHERE id = ?1", [key], |r| r.get(0)).optional()
}

/// Delete attachments no message refers to, once they are older than the grace period.
pub fn sweep_attachments(conn: &Connection, now: i64) -> rusqlite::Result<usize> {
    conn.execute(
        "DELETE FROM attachments WHERE created < ?1 AND id NOT IN (
           SELECT json_extract(ref.value, '$.key') FROM messages, json_each(messages.refs) AS ref
           WHERE messages.refs IS NOT NULL AND json_valid(messages.refs) AND json_extract(ref.value, '$.key') IS NOT NULL)",
        [now - ORPHAN_GRACE_MS],
    )
}

/// The chats API's state: the store, if `JAMMY_DATA_DIR` is set.
pub struct Chats(pub Option<Arc<Store>>);

impl Chats {
    pub fn new(store: Option<Arc<Store>>) -> Self {
        if let Some(store) = &store {
            if let Err(e) = sweep_attachments(&store.conn(), now_ms()) {
                eprintln!("jammy: can't clean up chat attachments: {e}");
            }
        }
        Self(store)
    }

    pub fn store(&self) -> Result<&Store, JsonResponse> {
        self.0.as_deref().ok_or_else(|| {
            fail(Status::ServiceUnavailable, "This Jammy server has nowhere to keep chats. Set JAMMY_DATA_DIR to a folder it can write to (the Docker image does) and restart it.")
        })
    }
}

fn broken(error: impl std::fmt::Display) -> JsonResponse {
    fail(Status::InternalServerError, format!("The chat database failed: {error}"))
}

type Handled = Result<JsonResponse, JsonResponse>;

#[get("/?<since>")]
pub fn index(since: Option<i64>, chats: &State<Chats>) -> Handled {
    let store = chats.store()?;
    Ok(reply(Status::Ok, list(&store.conn(), since.unwrap_or(0)).map_err(broken)?))
}

#[get("/<id>")]
pub fn read(id: &str, chats: &State<Chats>) -> Handled {
    let store = chats.store()?;
    let chat = if valid_id(id) { load(&store.conn(), id).map_err(broken)? } else { None };
    chat.map(|chat| reply(Status::Ok, chat)).ok_or_else(|| fail(Status::NotFound, "No such chat."))
}

#[put("/<id>", data = "<data>")]
pub async fn write(id: &str, data: Data<'_>, chats: &State<Chats>) -> Handled {
    let store = chats.store()?;
    let bytes = data.open(MAX_CHAT_MIB.mebibytes()).into_bytes().await.map_err(|_| fail(Status::BadRequest, "Unreadable request."))?;
    if !bytes.is_complete() {
        return Err(fail(Status::PayloadTooLarge, format!("A chat can be at most {MAX_CHAT_MIB} MiB.")));
    }
    let body: Value = serde_json::from_slice(&bytes).map_err(|_| fail(Status::BadRequest, "The request must be JSON."))?;
    let base = match &body["base"] {
        Value::Null => None,
        value => Some(value.as_i64().ok_or_else(|| fail(Status::BadRequest, "base must be a revision number or null."))?),
    };
    let result = put(&mut store.conn(), id, &body["chat"], base);
    match result {
        Ok(rev) => Ok(reply(Status::Ok, json!({ "rev": rev }))),
        Err(PutError::Conflict(chat)) => Err(reply(Status::Conflict, json!({ "error": "This chat changed on another device.", "chat": chat }))),
        Err(PutError::Gone) => Err(fail(Status::Gone, "This chat was deleted.")),
        Err(PutError::Invalid(message)) => Err(fail(Status::BadRequest, message)),
        Err(PutError::Db(e)) => Err(broken(e)),
    }
}

#[delete("/<id>")]
pub fn remove(id: &str, chats: &State<Chats>) -> Handled {
    let store = chats.store()?;
    if !valid_id(id) || !delete(&store.conn(), id).map_err(broken)? {
        return Err(fail(Status::NotFound, "No such chat."));
    }
    Ok((Status::NoContent, RawJson(String::new())))
}

#[get("/<key>")]
pub fn attachment(key: &str, chats: &State<Chats>) -> Result<RawText<String>, JsonResponse> {
    let store = chats.store()?;
    let data = if valid_token(key) { get_attachment(&store.conn(), key).map_err(broken)? } else { None };
    data.map(RawText).ok_or_else(|| fail(Status::NotFound, "No such attachment."))
}

#[put("/<key>", data = "<data>")]
pub async fn save_attachment(key: &str, data: Data<'_>, chats: &State<Chats>) -> Handled {
    let store = chats.store()?;
    if !valid_token(key) {
        return Err(fail(Status::NotFound, "That isn't a valid attachment key."));
    }
    let bytes = data.open(MAX_ATTACHMENT.bytes()).into_string().await.map_err(|_| fail(Status::BadRequest, "Attachments must be UTF-8 text or a data URL."))?;
    if !bytes.is_complete() {
        return Err(fail(Status::PayloadTooLarge, "The attachment is too large."));
    }
    match put_attachment(&store.conn(), key, &bytes).map_err(broken)? {
        Saved::Created => Ok((Status::Created, RawJson(String::new()))),
        Saved::Same => Ok((Status::NoContent, RawJson(String::new()))),
        Saved::Different => Err(fail(Status::Conflict, "A different attachment already has this key.")),
    }
}

#[cfg(test)]
mod tests;
