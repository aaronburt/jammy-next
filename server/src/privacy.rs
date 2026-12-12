//! The privacy shield's memory: the private details the user taught Jammy to hide (each with a placeholder label such
//! as `ADDRESS_A`) and the ones they said may be sent as they are. The swap itself happens in the workspace
//! (../workspace/sidecar/privacy.py); this keeps the list outside it, so the agent's shell can't read or change it,
//! and adds it to every request the workspace serves (`Workspace::reply`, `/complete`, the memory digest) while
//! `PRIVACY_SHIELD=on`. The workspace reports what the user decided on its cards with `privacy.learn` events, which
//! `replies::run_backend` passes to `learn`. See docs/privacy-shield.md.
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

const MAX_VALUE: usize = 500;

#[derive(Clone, Default)]
pub struct Privacy {
    store: Option<Arc<Store>>,
    enabled: bool,
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// The same text however it is cased or spaced, for spotting a detail that is already listed.
fn key(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

/// A placeholder label: capitals, digits and underscores, starting with a letter. `None` when nothing usable is left.
pub fn clean_label(label: &str) -> Option<String> {
    let mut out = String::new();
    for c in label.trim().chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_uppercase());
        } else if !out.ends_with('_') && !out.is_empty() {
            out.push('_');
        }
    }
    let out = out.trim_matches('_').chars().take(40).collect::<String>();
    match out.chars().next() {
        Some(c) if c.is_ascii_alphabetic() => Some(out),
        Some(_) => Some(format!("D_{out}")),
        None => None,
    }
}

fn letters(mut n: usize) -> String {
    let mut out = Vec::new();
    n += 1;
    while n > 0 {
        let rest = (n - 1) % 26;
        out.push((b'A' + rest as u8) as char);
        n = (n - 1) / 26;
    }
    out.iter().rev().collect()
}

impl Privacy {
    pub fn new(store: Option<Arc<Store>>, enabled: bool) -> Self {
        Self { store, enabled }
    }

    /// On when `PRIVACY_SHIELD` is on, true, yes or 1.
    pub fn from_env(store: Option<Arc<Store>>) -> Self {
        let on = env_var("PRIVACY_SHIELD").is_some_and(|v| matches!(v.trim().to_lowercase().as_str(), "on" | "true" | "yes" | "1"));
        Self::new(store, on)
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// What the workspace gets: the facts to hide (everywhere, plus this chat's own) and the details allowed.
    fn view_for(&self, chat: Option<&str>) -> Value {
        let Some(store) = &self.store else {
            return json!({ "facts": [], "allowed": [] });
        };
        let conn = store.conn();
        let rows = || -> rusqlite::Result<(Vec<Value>, Vec<Value>)> {
            let mut statement = conn.prepare(
                "SELECT action, label, value FROM privacy_facts WHERE chat_id IS NULL OR chat_id = ?1 ORDER BY id",
            )?;
            let mut facts = Vec::new();
            let mut allowed = Vec::new();
            let found = statement.query_map([chat.unwrap_or("")], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?, row.get::<_, String>(2)?))
            })?;
            for row in found {
                let (action, label, value) = row?;
                match (action.as_str(), label) {
                    ("hide", Some(label)) => facts.push(json!({ "label": label, "value": value })),
                    ("allow", _) => allowed.push(Value::String(value)),
                    _ => {}
                }
            }
            Ok((facts, allowed))
        };
        let (facts, allowed) = rows().unwrap_or_default();
        json!({ "facts": facts, "allowed": allowed })
    }

    /// The request body with `privacy` added while the shield is on. Whatever the page sent under that name is dropped.
    pub fn apply(&self, body: Vec<u8>) -> Vec<u8> {
        let Ok(Value::Object(mut object)) = serde_json::from_slice::<Value>(&body) else {
            return body;
        };
        if !self.enabled && !object.contains_key("privacy") {
            return body;
        }
        object.remove("privacy");
        if self.enabled {
            let chat = object.get("chat_id").and_then(Value::as_str).map(str::to_owned);
            object.insert("privacy".into(), self.view_for(chat.as_deref()));
        }
        serde_json::to_vec(&Value::Object(object)).unwrap_or(body)
    }

    /// Keeps what the user decided on a privacy card (a `privacy.learn` event's data): `{"action": "hide", "value",
    /// "label", "scope": "all" | "chat"}` or `{"action": "allow", "value"}`. `chat` is the chat the reply belongs to.
    pub fn learn(&self, chat: Option<&str>, data: &str) {
        let Some(store) = &self.store else { return };
        let Ok(event) = serde_json::from_str::<Value>(data) else { return };
        let value = event["value"].as_str().unwrap_or_default().trim();
        if value.chars().count() < 2 || value.chars().count() > MAX_VALUE {
            return;
        }
        let action = event["action"].as_str().unwrap_or_default();
        let chat = if event["scope"] == "chat" { chat } else { None };
        let label = event["label"].as_str().and_then(clean_label);
        let conn = store.conn();
        let result = match action {
            "hide" => label.map_or(Ok(()), |label| insert(&conn, "hide", Some(&label), value, chat)),
            "allow" => insert(&conn, "allow", None, value, None),
            _ => Ok(()),
        };
        if let Err(e) = result {
            eprintln!("jammy: couldn't keep a privacy shield decision: {e}");
        }
    }
}

/// Adds a fact unless the same detail is already listed for that scope (or everywhere). A detail moves between hide
/// and allow when the user changes their mind.
fn insert(conn: &Connection, action: &str, label: Option<&str>, value: &str, chat: Option<&str>) -> rusqlite::Result<()> {
    let wanted = key(value);
    let mut statement = conn.prepare("SELECT id, action, chat_id, value FROM privacy_facts")?;
    let existing = statement
        .query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?, row.get::<_, Option<String>>(2)?, row.get::<_, String>(3)?)))?
        .filter_map(Result::ok)
        .filter(|(_, _, _, v)| key(v) == wanted)
        .collect::<Vec<_>>();
    if existing.iter().any(|(_, a, c, _)| a == action && (c.is_none() || c.as_deref() == chat)) {
        return Ok(());
    }
    // An answer for every chat replaces what was decided before about the same detail.
    if chat.is_none() {
        for (id, _, _, _) in &existing {
            conn.execute("DELETE FROM privacy_facts WHERE id = ?1", [id])?;
        }
    }
    conn.execute(
        "INSERT INTO privacy_facts (action, label, value, chat_id, created) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![action, label, value, chat, now()],
    )?;
    Ok(())
}

/// A label not used by another fact that applies everywhere: `base` itself if free, else `base_A`, `base_B`, ...
fn free_label(conn: &Connection, base: &str, except: Option<i64>) -> rusqlite::Result<String> {
    let taken = |label: &str| -> rusqlite::Result<bool> {
        conn.query_row(
            "SELECT COUNT(*) FROM privacy_facts WHERE label = ?1 AND action = 'hide' AND id != ?2",
            params![label, except.unwrap_or(-1)],
            |row| row.get::<_, i64>(0),
        )
        .map(|n| n > 0)
    };
    if !taken(base)? {
        return Ok(base.to_owned());
    }
    for n in 0..2000 {
        let label = format!("{base}_{}", letters(n));
        if !taken(&label)? {
            return Ok(label);
        }
    }
    Ok(format!("{base}_{}", now()))
}

fn list(store: &Store) -> rusqlite::Result<Value> {
    let conn = store.conn();
    let mut statement = conn.prepare(
        "SELECT p.id, p.action, p.label, p.value, p.chat_id, c.title, p.created FROM privacy_facts p
         LEFT JOIN chats c ON c.id = p.chat_id ORDER BY p.action DESC, p.chat_id IS NOT NULL, p.label, p.value",
    )?;
    let rows = statement
        .query_map([], |row| {
            Ok(json!({
                "id": row.get::<_, i64>(0)?, "action": row.get::<_, String>(1)?, "label": row.get::<_, Option<String>>(2)?,
                "value": row.get::<_, String>(3)?, "chat_id": row.get::<_, Option<String>>(4)?,
                "chat_title": row.get::<_, Option<String>>(5)?, "created": row.get::<_, i64>(6)?,
            }))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(Value::Array(rows))
}

type Answer = Result<RawJson<String>, (Status, String)>;

async fn describe(privacy: &Privacy, workspace: Option<&Workspace>) -> Answer {
    let facts = match &privacy.store {
        Some(store) => list(store).map_err(|e| (Status::InternalServerError, format!("can't read the list: {e}")))?,
        None => json!([]),
    };
    // Whether the local detector (the `privacy` container) is set up and has its model loaded.
    let detector = match (privacy.enabled, workspace) {
        (true, Some(workspace)) => match workspace.call(reqwest::Method::GET, "/privacy", None, Duration::from_secs(15)).await {
            Ok((200, text)) => serde_json::from_str(&text).unwrap_or(Value::Null),
            Ok((status, text)) => json!({ "ok": false, "error": format!("The workspace returned {status}: {}", text.chars().take(300).collect::<String>()) }),
            Err(e) => json!({ "ok": false, "error": e }),
        },
        _ => Value::Null,
    };
    Ok(RawJson(json!({ "enabled": privacy.enabled, "can_save": privacy.store.is_some(), "detector": detector, "facts": facts }).to_string()))
}

#[get("/")]
pub async fn read(privacy: &State<Privacy>, workspace: &State<Option<Arc<Workspace>>>) -> Answer {
    describe(privacy, workspace.inner().as_deref()).await
}

async fn body(data: Data<'_>) -> Result<Value, (Status, String)> {
    let bytes = data.open(8.kibibytes()).into_bytes().await.map_err(|_| (Status::BadRequest, "Unreadable request.".to_owned()))?;
    serde_json::from_slice(&bytes).map_err(|_| (Status::BadRequest, "Send JSON like {\"value\": \"...\", \"label\": \"HOME_ADDRESS\"}.".to_owned()))
}

fn store(privacy: &Privacy) -> Result<&Arc<Store>, (Status, String)> {
    privacy.store.as_ref().ok_or((Status::ServiceUnavailable, "Jammy has nowhere to save this. Set JAMMY_DATA_DIR.".into()))
}

fn read_value(given: &Value) -> Result<String, (Status, String)> {
    let value = given["value"].as_str().unwrap_or_default().trim().to_owned();
    let count = value.chars().count();
    if !(2..=MAX_VALUE).contains(&count) {
        return Err((Status::BadRequest, format!("The detail must be 2 to {MAX_VALUE} characters.")));
    }
    Ok(value)
}

/// `{"value", "label"?}` to hide a detail in every chat, or `{"value", "action": "allow"}` to let it through.
#[post("/", data = "<data>")]
pub async fn create(data: Data<'_>, privacy: &State<Privacy>, workspace: &State<Option<Arc<Workspace>>>) -> Answer {
    let given = body(data).await?;
    let value = read_value(&given)?;
    let store = store(privacy)?;
    {
        let conn = store.conn();
        let fail = |e: rusqlite::Error| (Status::InternalServerError, format!("can't save it: {e}"));
        if given["action"] == "allow" {
            insert(&conn, "allow", None, &value, None).map_err(fail)?;
        } else {
            let base = given["label"].as_str().and_then(clean_label).unwrap_or_else(|| "DETAIL".into());
            let label = free_label(&conn, &base, None).map_err(fail)?;
            insert(&conn, "hide", Some(&label), &value, None).map_err(fail)?;
        }
    }
    describe(privacy, workspace.inner().as_deref()).await
}

/// `{"label"?, "value"?, "everywhere"?: true}`: rename a placeholder, correct a detail, or make a chat's own fact apply
/// to every chat.
#[put("/<id>", data = "<data>")]
pub async fn update(id: i64, data: Data<'_>, privacy: &State<Privacy>, workspace: &State<Option<Arc<Workspace>>>) -> Answer {
    let given = body(data).await?;
    let store = store(privacy)?;
    {
        let conn = store.conn();
        let fail = |e: rusqlite::Error| (Status::InternalServerError, format!("can't save it: {e}"));
        let found = conn
            .query_row("SELECT action FROM privacy_facts WHERE id = ?1", [id], |row| row.get::<_, String>(0))
            .optional()
            .map_err(fail)?
            .ok_or((Status::NotFound, "There is no such detail.".to_owned()))?;
        if given.get("value").is_some() {
            let value = read_value(&given)?;
            conn.execute("UPDATE privacy_facts SET value = ?1 WHERE id = ?2", params![value, id]).map_err(fail)?;
        }
        if found == "hide" {
            if let Some(label) = given["label"].as_str() {
                let base = clean_label(label).ok_or((Status::BadRequest, "A label needs at least one letter.".to_owned()))?;
                let label = free_label(&conn, &base, Some(id)).map_err(fail)?;
                conn.execute("UPDATE privacy_facts SET label = ?1 WHERE id = ?2", params![label, id]).map_err(fail)?;
            }
        }
        if given["everywhere"] == true {
            conn.execute("UPDATE privacy_facts SET chat_id = NULL WHERE id = ?1", [id]).map_err(fail)?;
        }
    }
    describe(privacy, workspace.inner().as_deref()).await
}

#[delete("/<id>")]
pub async fn remove(id: i64, privacy: &State<Privacy>, workspace: &State<Option<Arc<Workspace>>>) -> Answer {
    let store = store(privacy)?;
    let gone = store
        .conn()
        .execute("DELETE FROM privacy_facts WHERE id = ?1", [id])
        .map_err(|e| (Status::InternalServerError, format!("can't delete it: {e}")))?;
    if gone == 0 {
        return Err((Status::NotFound, "There is no such detail.".into()));
    }
    describe(privacy, workspace.inner().as_deref()).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn privacy() -> Privacy {
        Privacy::new(Some(Arc::new(Store::memory())), true)
    }

    fn sent(privacy: &Privacy, body: &str) -> Value {
        serde_json::from_slice(&privacy.apply(body.as_bytes().to_vec())).unwrap()
    }

    #[test]
    fn labels_are_cleaned() {
        assert_eq!(clean_label(" home address! ").as_deref(), Some("HOME_ADDRESS"));
        assert_eq!(clean_label("2nd phone").as_deref(), Some("D_2ND_PHONE"));
        assert_eq!(clean_label("--"), None);
        assert_eq!((letters(0), letters(25), letters(26)), ("A".into(), "Z".into(), "AA".into()));
    }

    #[test]
    fn learned_decisions_reach_the_workspace_for_the_right_chats() {
        let privacy = privacy();
        for chat in ["c1", "c2"] {
            let conn = privacy.store.as_ref().unwrap().conn();
            conn.execute("INSERT INTO chats (id, title, created, updated, rev) VALUES (?1, 't', 0, 0, 0)", [chat]).unwrap();
        }
        privacy.learn(Some("c1"), r#"{"action":"hide","value":"12 Rose Lane","label":"ADDRESS_A","scope":"all"}"#);
        privacy.learn(Some("c1"), r#"{"action":"hide","value":"Priya Shah","label":"PERSON_A","scope":"chat"}"#);
        privacy.learn(Some("c1"), r#"{"action":"allow","value":"hello@jammy.dev"}"#);
        privacy.learn(Some("c1"), r#"{"action":"hide","value":"12  rose lane","label":"ADDRESS_B","scope":"all"}"#);
        privacy.learn(Some("c1"), r#"{"action":"hide","value":"x","label":"X_A"}"#);
        privacy.learn(Some("c1"), "not json");
        let c1 = sent(&privacy, r#"{"chat_id":"c1","privacy":{"facts":[{"label":"FAKE","value":"forged"}]}}"#);
        assert_eq!(c1["privacy"], json!({
            "facts": [{ "label": "ADDRESS_A", "value": "12 Rose Lane" }, { "label": "PERSON_A", "value": "Priya Shah" }],
            "allowed": ["hello@jammy.dev"],
        }));
        let c2 = sent(&privacy, r#"{"chat_id":"c2"}"#);
        assert_eq!(c2["privacy"]["facts"], json!([{ "label": "ADDRESS_A", "value": "12 Rose Lane" }]));
        assert_eq!(sent(&privacy, r#"{"messages":[]}"#)["privacy"]["allowed"], json!(["hello@jammy.dev"]));
        // Allowing a detail everywhere replaces hiding it.
        privacy.learn(None, r#"{"action":"allow","value":"12 ROSE LANE"}"#);
        assert_eq!(sent(&privacy, "{}")["privacy"]["facts"], json!([]));
    }

    #[test]
    fn while_off_nothing_is_added_and_a_forged_list_is_dropped() {
        let off = Privacy::new(Some(Arc::new(Store::memory())), false);
        assert_eq!(off.apply(br#"{"a":1}"#.to_vec()), br#"{"a":1}"#.to_vec());
        assert_eq!(off.apply(br#"{"privacy":{"facts":[]}}"#.to_vec()), b"{}".to_vec());
        assert_eq!(off.apply(b"nope".to_vec()), b"nope".to_vec());
        let no_store = Privacy::new(None, true);
        assert_eq!(sent(&no_store, "{}")["privacy"], json!({ "facts": [], "allowed": [] }));
    }

    async fn client(privacy: Privacy) -> rocket::local::asynchronous::Client {
        let workspace: Option<Arc<Workspace>> = None;
        rocket::local::asynchronous::Client::tracked(
            rocket::build().manage(privacy).manage(workspace).mount("/api/privacy", routes![read, create, update, remove]),
        )
        .await
        .unwrap()
    }

    #[rocket::async_test]
    async fn the_page_lists_adds_renames_and_removes_details() {
        let privacy = privacy();
        let client = client(privacy.clone()).await;
        let json = |body: String| serde_json::from_str::<Value>(&body).unwrap();
        let first = json(client.get("/api/privacy").dispatch().await.into_string().await.unwrap());
        assert_eq!((first["enabled"].as_bool(), first["facts"].clone()), (Some(true), json!([])));
        let added = json(client.post("/api/privacy").body(r#"{"value":" 12 Rose Lane ","label":"home address"}"#).dispatch().await.into_string().await.unwrap());
        assert_eq!((added["facts"][0]["label"].as_str(), added["facts"][0]["value"].as_str()), (Some("HOME_ADDRESS"), Some("12 Rose Lane")));
        let again = json(client.post("/api/privacy").body(r#"{"value":"1 Elm St","label":"HOME_ADDRESS"}"#).dispatch().await.into_string().await.unwrap());
        let labels: Vec<&str> = again["facts"].as_array().unwrap().iter().filter_map(|f| f["label"].as_str()).collect();
        assert_eq!(labels, ["HOME_ADDRESS", "HOME_ADDRESS_A"]);
        client.post("/api/privacy").body(r#"{"value":"jammy.dev","action":"allow"}"#).dispatch().await;
        let id = again["facts"][1]["id"].as_i64().unwrap();
        let renamed = json(client.put(format!("/api/privacy/{id}")).body(r#"{"label":"work address"}"#).dispatch().await.into_string().await.unwrap());
        assert!(renamed["facts"].as_array().unwrap().iter().any(|f| f["label"] == "WORK_ADDRESS"));
        assert_eq!(client.put(format!("/api/privacy/{id}")).body(r#"{"label":"__"}"#).dispatch().await.status(), Status::BadRequest);
        assert_eq!(client.post("/api/privacy").body(r#"{"value":"x"}"#).dispatch().await.status(), Status::BadRequest);
        assert_eq!(client.delete(format!("/api/privacy/{id}")).dispatch().await.status(), Status::Ok);
        assert_eq!(client.delete(format!("/api/privacy/{id}")).dispatch().await.status(), Status::NotFound);
        let workspace_view = sent(&privacy, "{}");
        assert_eq!(workspace_view["privacy"], json!({ "facts": [{ "label": "HOME_ADDRESS", "value": "12 Rose Lane" }], "allowed": ["jammy.dev"] }));
    }
}
