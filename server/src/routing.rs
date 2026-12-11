//! A log of the workspace router's decisions and the agent's effort raises, so it is easy to tell whether chats move
//! up too often. Every finished reply that carries one is written to the server log and the `route_log` table, and
//! `GET /api/routing` counts them (last day, last week, all time) next to the number of replies, with the latest few.
//!
//! The decisions themselves are made in the workspace (`../workspace/sidecar/router.py` and `effort.py`): `routed` on a
//! reply says what the router did (`change`: `first` for a chat's first reply, `up` for a move, `stay` when a later
//! check kept the chat where it was), and `raised` lists the agent's effort raises.
use super::chats::now_ms;
use super::store::Store;
use rocket::http::Status;
use rocket::response::content::RawJson;
use rocket::State;
use rusqlite::{params, Connection};
use serde_json::{json, Map, Value};
use std::sync::Arc;

/// The kinds of entry: a chat's first route, the router's fallback to MODEL_NAME, a later check that kept the route,
/// a move up, and an effort raise.
pub const KINDS: [&str; 5] = ["route", "fallback", "check", "reroute", "effort"];
const RECENT: usize = 30;
const DAY: i64 = 24 * 60 * 60 * 1000;

#[derive(Clone, Default)]
pub struct Log(Option<Arc<Store>>);

impl Log {
    pub fn new(store: Option<Arc<Store>>) -> Self {
        Self(store)
    }
}

struct Entry {
    kind: &'static str,
    from: Option<String>,
    to: Option<String>,
    reason: String,
}

fn text(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

/// The entries a finished reply's meta (from `replies::build_reply`) holds.
fn entries(meta: &Map<String, Value>) -> Vec<Entry> {
    let mut out = Vec::new();
    if let Some(routed) = meta.get("routed") {
        let route = text(&routed["route"]);
        let reason = text(&routed["reason"]).or_else(|| text(&routed["error"])).unwrap_or_default();
        let model = text(&routed["model"]);
        let label = |route: &Option<String>| route.clone().map(|r| format!("{r} ({})", model.as_deref().unwrap_or("?")));
        out.push(match routed["change"].as_str() {
            Some("up") => Entry { kind: "reroute", from: text(&routed["from"]).or(Some("default".into())), to: label(&route), reason },
            Some("stay") => {
                let said = text(&routed["said"]).map(|s| format!("router said {s}"));
                let reason = [said, Some(reason).filter(|r| !r.is_empty())].into_iter().flatten().collect::<Vec<_>>().join(": ");
                Entry { kind: "check", from: route.clone(), to: route, reason }
            }
            // `first`, or a workspace from before rerouting.
            _ if route.is_some() => Entry { kind: "route", from: None, to: label(&route), reason },
            _ => Entry { kind: "fallback", from: None, to: model, reason },
        });
    }
    for raised in meta.get("raised").and_then(Value::as_array).into_iter().flatten() {
        out.push(Entry { kind: "effort", from: text(&raised["from"]), to: text(&raised["to"]), reason: text(&raised["reason"]).unwrap_or_default() });
    }
    out
}

/// Logs and stores a finished reply's routing decisions and effort raises.
pub fn record(conn: &Connection, chat_id: &str, meta: &Map<String, Value>) -> rusqlite::Result<usize> {
    let found = entries(meta);
    let at = now_ms();
    for e in &found {
        let short: String = chat_id.chars().take(12).collect();
        eprintln!(
            "jammy: {} in chat {short}: {} -> {}{}",
            e.kind,
            e.from.as_deref().unwrap_or("-"),
            e.to.as_deref().unwrap_or("-"),
            if e.reason.is_empty() { String::new() } else { format!(" ({})", e.reason) }
        );
        conn.execute(
            "INSERT INTO route_log (at, chat_id, kind, from_value, to_value, reason) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![at, chat_id, e.kind, e.from, e.to, e.reason.chars().take(300).collect::<String>()],
        )?;
    }
    Ok(found.len())
}

/// Counts per kind and the number of replies since `since` (milliseconds; 0 for all time).
fn counts(conn: &Connection, since: i64) -> rusqlite::Result<Value> {
    let mut out = Map::new();
    for kind in KINDS {
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM route_log WHERE kind = ?1 AND at >= ?2", params![kind, since], |r| r.get(0))?;
        out.insert(kind.into(), json!(n));
    }
    let replies: i64 = conn.query_row("SELECT COUNT(*) FROM messages WHERE role = 'assistant' AND created >= ?1", [since], |r| r.get(0))?;
    out.insert("replies".into(), json!(replies));
    Ok(Value::Object(out))
}

pub fn stats(conn: &Connection, now: i64) -> rusqlite::Result<Value> {
    let mut statement = conn.prepare("SELECT at, chat_id, kind, from_value, to_value, reason FROM route_log ORDER BY id DESC LIMIT ?1")?;
    let recent = statement
        .query_map([RECENT as i64], |r| {
            Ok(json!({
                "at": r.get::<_, i64>(0)?, "chat": r.get::<_, String>(1)?, "kind": r.get::<_, String>(2)?,
                "from": r.get::<_, Option<String>>(3)?, "to": r.get::<_, Option<String>>(4)?, "reason": r.get::<_, String>(5)?,
            }))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(json!({
        "day": counts(conn, now - DAY)?,
        "week": counts(conn, now - 7 * DAY)?,
        "all": counts(conn, 0)?,
        "recent": recent,
    }))
}

#[get("/")]
pub async fn read(log: &State<Log>) -> Result<RawJson<String>, Status> {
    let Some(store) = log.0.clone() else { return Err(Status::ServiceUnavailable) };
    let found = rocket::tokio::task::spawn_blocking(move || stats(&store.conn(), now_ms())).await.map_err(|_| Status::InternalServerError)?;
    found.map(|v| RawJson(v.to_string())).map_err(|e| {
        eprintln!("jammy: can't read the routing log: {e}");
        Status::InternalServerError
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap()
    }

    #[test]
    fn every_decision_and_raise_is_counted_with_the_replies() {
        let store = Store::memory();
        let conn = store.conn();
        conn.execute("INSERT INTO chats (id, title, created, updated, rev) VALUES ('c1', 't', 0, 0, 1)", []).unwrap();
        let now = now_ms();
        for seq in 0..4 {
            conn.execute("INSERT INTO messages (chat_id, seq, id, role, content, created) VALUES ('c1', ?1, ?2, 'assistant', '', ?3)", params![seq, format!("m{seq}"), now]).unwrap();
        }
        let replies = [
            json!({ "routed": { "route": "general", "model": "ds", "change": "first", "reason": "a greeting" } }),
            json!({ "routed": { "route": "general", "model": "ds", "change": "stay", "said": "general", "reason": "thanks" } }),
            json!({ "routed": { "route": "private", "model": "glm", "change": "up", "from": "general", "reason": "medical records" },
                    "raised": [{ "from": "medium", "to": "high", "reason": "subtle bug" }] }),
            json!({ "routed": { "route": null, "model": "default-model", "error": "the router failed" } }),
            json!({ "by": { "model": "ds" } }),
        ];
        let logged: usize = replies.iter().map(|r| record(&conn, "c1", &meta(r.clone())).unwrap()).sum();
        assert_eq!(logged, 5);
        let found = stats(&conn, now_ms()).unwrap();
        for window in ["day", "week", "all"] {
            assert_eq!(found[window], json!({ "route": 1, "fallback": 1, "check": 1, "reroute": 1, "effort": 1, "replies": 4 }), "{window}");
        }
        let recent = found["recent"].as_array().unwrap();
        assert_eq!(recent.len(), 5);
        assert_eq!((recent[0]["kind"].as_str(), recent[0]["to"].as_str()), (Some("fallback"), Some("default-model")));
        let up = recent.iter().find(|e| e["kind"] == "reroute").unwrap();
        assert_eq!((up["from"].as_str(), up["to"].as_str(), up["reason"].as_str()), (Some("general"), Some("private (glm)"), Some("medical records")));
        let check = recent.iter().find(|e| e["kind"] == "check").unwrap();
        assert_eq!(check["reason"], "router said general: thanks");
        // Old entries fall out of the day's counts.
        conn.execute("UPDATE route_log SET at = at - 2 * ?1", [DAY]).unwrap();
        assert_eq!(stats(&conn, now_ms()).unwrap()["day"]["reroute"], 0);
        assert_eq!(stats(&conn, now_ms()).unwrap()["week"]["reroute"], 1);
    }
}
