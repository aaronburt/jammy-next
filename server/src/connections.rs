//! Connections: HTTP APIs the agent may call without ever seeing their address or secrets (docs/connections.md).
//!
//! The workspace's shell has sudo, so anything the workspace is given (its environment, a reply's body, a file) can be
//! read by the agent. A connection's base URL and secret headers therefore stay here, in the server's database, and
//! the agent only gets its name, its note and what it may call. The agent's `call_connection` tool asks this server
//! (`POST /internal/connections/<slug>/request`, with the workspace's token), and the server:
//!
//! - checks the method and path against the connection's own lists, which the agent can't change;
//! - for a call that needs approval (every call, or every one that isn't GET or HEAD), wants the id of an approval card
//!   the user answered with Approve for exactly that call: the server saw the card go out and the answer come back, so a
//!   shell that skips the sidecar's own check still can't make the call;
//! - sends it with the secret headers, follows no redirects, and replaces the URL, host and every secret value in what
//!   comes back with `[hidden]`.
//!
//! The page sees neither the URL nor the header values again after saving them, and changing the URL needs the secret
//! values typed again, so a saved token can't be pointed at another address without the user retyping it.
use super::jobs::{fail, json_body, reply, Access, JsonResponse};
use super::mcp::slug;
use super::store::Store;
use super::{random_id, valid_token};
use rocket::data::Data;
use rocket::http::Status;
use rocket::State;
use rusqlite::{params, OptionalExtension, Row};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const METHODS: [&str; 6] = ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE"];
const POLICIES: [&str; 3] = ["writes", "always", "never"];
const MAX_CONNECTIONS: i64 = 30;
const MAX_HEADERS: usize = 16;
const MAX_PATHS: usize = 32;
/// The most of a response the agent gets back.
const MAX_RESPONSE: usize = 256 * 1024;
/// How long an approved call may wait to be made, and how many open cards are remembered.
const GRANT_SECONDS: u64 = 15 * 60;
const MAX_GRANTS: usize = 500;
pub const HIDDEN: &str = "[hidden]";

#[derive(Clone, Debug, PartialEq)]
struct Connection {
    id: String,
    name: String,
    slug: String,
    note: String,
    url: String,
    headers: Map<String, Value>,
    methods: Vec<String>,
    paths: Vec<String>,
    approval: String,
    enabled: bool,
}

const COLUMNS: &str = "id, name, slug, note, url, headers, methods, paths, approval, enabled";

fn list_of(text: String) -> Vec<String> {
    serde_json::from_str(&text).unwrap_or_default()
}

fn connection_from(row: &Row) -> rusqlite::Result<Connection> {
    Ok(Connection {
        id: row.get(0)?,
        name: row.get(1)?,
        slug: row.get(2)?,
        note: row.get(3)?,
        url: row.get(4)?,
        headers: serde_json::from_str::<Value>(&row.get::<_, String>(5)?).ok().and_then(|v| v.as_object().cloned()).unwrap_or_default(),
        methods: list_of(row.get(6)?),
        paths: list_of(row.get(7)?),
        approval: row.get(8)?,
        enabled: row.get(9)?,
    })
}

impl Connection {
    /// What the page sees: never the URL or a header's value.
    fn view(&self) -> Value {
        json!({
            "id": self.id,
            "name": self.name,
            "slug": self.slug,
            "note": self.note,
            "url_set": !self.url.is_empty(),
            "headers": self.headers.keys().map(|name| json!({ "name": name, "set": true })).collect::<Vec<_>>(),
            "methods": self.methods,
            "paths": self.paths,
            "approval": self.approval,
            "enabled": self.enabled,
        })
    }

    /// What the workspace gets with each reply: enough for the agent to know what it may call, and nothing secret.
    fn public(&self) -> Value {
        json!({
            "slug": self.slug,
            "name": self.name,
            "note": self.note,
            "methods": self.methods,
            "paths": self.paths,
            "approval": self.approval,
        })
    }

    fn needs_approval(&self, method: &str) -> bool {
        match self.approval.as_str() {
            "never" => false,
            "always" => true,
            _ => !matches!(method, "GET" | "HEAD"),
        }
    }

    /// Every string that would give the address or a secret away, longest first.
    fn secrets(&self) -> Vec<String> {
        let mut found: Vec<String> = vec![];
        let mut add = |text: &str| {
            let text = text.trim();
            if text.len() >= 4 && !found.iter().any(|f| f == text) {
                found.push(text.to_owned());
            }
        };
        for value in self.headers.values().filter_map(Value::as_str) {
            add(value);
            // `Bearer <token>`: the token on its own too.
            for word in value.split_whitespace().filter(|w| w.len() >= 8) {
                add(word);
            }
        }
        if let Ok(url) = reqwest::Url::parse(&self.url) {
            add(self.url.trim_end_matches('/'));
            let rest = self.url.split_once("://").map_or(self.url.as_str(), |(_, rest)| rest);
            add(rest.trim_end_matches('/'));
            if let Some(host) = url.host_str() {
                if let Some(port) = url.port() {
                    add(&format!("{host}:{port}"));
                }
                add(host);
            }
            if !url.username().is_empty() {
                add(url.username());
            }
            if let Some(password) = url.password() {
                add(password);
            }
        }
        found.sort_by_key(|s| std::cmp::Reverse(s.len()));
        found
    }
}

/// Replaces every secret in `text` with `[hidden]`.
fn scrub(text: &str, secrets: &[String]) -> String {
    let mut out = text.to_owned();
    for secret in secrets {
        if out.contains(secret.as_str()) {
            out = out.replace(secret.as_str(), HIDDEN);
        }
    }
    out
}

fn text(body: &Value, key: &str, old: &str, max: usize, lines: bool) -> Result<String, String> {
    let value = match body.get(key) {
        Some(Value::String(s)) => s.trim().to_owned(),
        Some(Value::Null) | None => old.to_owned(),
        Some(_) => return Err(format!("{key} must be text.")),
    };
    if value.chars().count() > max {
        return Err(format!("{key} can be at most {max} characters."));
    }
    if value.chars().any(|c| c.is_control() && !(lines && (c == '\n' || c == '\t'))) {
        return Err(format!("{key} has characters it can't take."));
    }
    Ok(value)
}

fn header_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 64 && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+.^_`|~-".contains(&b))
}

/// A path the agent sends: absolute, with an optional query, and nothing that could step outside an allowed prefix
/// (`..`, `//`, backslashes, encoded dots and slashes) or change the host.
pub fn clean_path(path: &str) -> Result<(), String> {
    if !path.starts_with('/') || path.starts_with("//") {
        return Err("The path must start with a single /.".into());
    }
    if path.len() > 2000 || path.chars().any(|c| c.is_whitespace() || c.is_control() || c == '\\' || c == '#') {
        return Err("The path can't hold spaces, backslashes, # or control characters.".into());
    }
    let (route, _) = path.split_once('?').unwrap_or((path, ""));
    let lower = route.to_ascii_lowercase();
    if route.contains("//") || route.split('/').any(|part| part == "." || part == "..") || lower.contains("%2e") || lower.contains("%2f") || lower.contains("%5c") {
        return Err("The path can't hold //, . or .. parts, or encoded dots and slashes.".into());
    }
    Ok(())
}

/// Whether `path` (already clean) is under one of the allowed prefixes. `/api/` allows `/api/states`; `/api` allows
/// `/api` and `/api/states` but not `/apiary`.
fn allowed(path: &str, prefixes: &[String]) -> bool {
    let (route, _) = path.split_once('?').unwrap_or((path, ""));
    prefixes.iter().any(|prefix| {
        prefix == "/"
            || route == prefix
            || (route.starts_with(prefix.as_str()) && (prefix.ends_with('/') || route[prefix.len()..].starts_with('/')))
    })
}

fn read_connection(body: &Value, old: Option<&Connection>) -> Result<Connection, String> {
    if !body.is_object() {
        return Err("The request must be a JSON object.".into());
    }
    let blank = Connection {
        id: random_id(),
        name: String::new(),
        slug: String::new(),
        note: String::new(),
        url: String::new(),
        headers: Map::new(),
        methods: vec!["GET".into()],
        paths: vec!["/".into()],
        approval: "writes".into(),
        enabled: true,
    };
    let creating = old.is_none();
    let old = old.unwrap_or(&blank);
    let name = text(body, "name", &old.name, 80, false)?;
    if name.is_empty() {
        return Err("Give the connection a name.".into());
    }
    let note = text(body, "note", &old.note, 2000, true)?;
    // The page never gets the URL back, so it only sends one when the user types a new one.
    let new_url = match body.get("url") {
        Some(Value::String(url)) if !url.trim().is_empty() => Some(url.trim().to_owned()),
        Some(Value::String(_)) | Some(Value::Null) | None => None,
        Some(_) => return Err("url must be text.".into()),
    };
    if creating && new_url.is_none() {
        return Err("Enter the base URL, such as http://192.168.1.20:8123.".into());
    }
    let url = match &new_url {
        Some(url) => {
            let parsed = reqwest::Url::parse(url).map_err(|_| "Enter the base URL, starting with http:// or https://.".to_owned())?;
            if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() || url.len() > 2000 {
                return Err("Enter the base URL, starting with http:// or https://.".into());
            }
            if parsed.query().is_some() || parsed.fragment().is_some() {
                return Err("Leave the query out of the base URL; put a token in a header instead.".into());
            }
            url.trim_end_matches('/').to_owned()
        }
        None => old.url.clone(),
    };
    let headers = match body.get("headers") {
        None => old.headers.clone(),
        Some(list) => {
            let list = list.as_array().ok_or("headers must be a list.")?;
            if list.len() > MAX_HEADERS {
                return Err(format!("At most {MAX_HEADERS} headers."));
            }
            let mut out = Map::new();
            for item in list {
                let name = item["name"].as_str().unwrap_or_default().trim();
                if !header_name(name) {
                    return Err(format!("{name:?} isn't a valid header name."));
                }
                if out.keys().any(|k| k.eq_ignore_ascii_case(name)) {
                    return Err(format!("{name} is in the headers twice."));
                }
                let value = match &item["value"] {
                    Value::String(value) if !value.is_empty() => value.clone(),
                    Value::Null | Value::String(_) => match old.headers.get(name).and_then(Value::as_str) {
                        // A new URL needs the secrets typed again, so a saved token can't be sent somewhere new.
                        Some(_) if new_url.is_some() && !creating => {
                            return Err(format!("Type the value of {name} again: a changed URL needs its secrets entered again."))
                        }
                        Some(value) => value.to_owned(),
                        None => return Err(format!("Enter a value for {name}.")),
                    },
                    _ => return Err(format!("The value of {name} must be text.")),
                };
                if value.len() > 8192 || value.chars().any(|c| c == '\r' || c == '\n' || c == '\0') {
                    return Err(format!("The value of {name} must be one line of at most 8192 bytes."));
                }
                out.insert(name.to_owned(), Value::String(value));
            }
            out
        }
    };
    if new_url.is_some() && !creating && body.get("headers").is_none() && !old.headers.is_empty() {
        return Err("Type the header values again: a changed URL needs its secrets entered again.".into());
    }
    let methods = match body.get("methods") {
        None => old.methods.clone(),
        Some(Value::Array(list)) => {
            let mut out = vec![];
            for method in list {
                let method = method.as_str().unwrap_or_default().to_ascii_uppercase();
                if !METHODS.contains(&method.as_str()) {
                    return Err(format!("methods can only be {}.", METHODS.join(", ")));
                }
                if !out.contains(&method) {
                    out.push(method);
                }
            }
            out.sort_by_key(|m| METHODS.iter().position(|x| x == m));
            out
        }
        Some(_) => return Err("methods must be a list.".into()),
    };
    if methods.is_empty() {
        return Err("Allow at least one method.".into());
    }
    let paths = match body.get("paths") {
        None => old.paths.clone(),
        Some(Value::Array(list)) => {
            if list.len() > MAX_PATHS {
                return Err(format!("At most {MAX_PATHS} paths."));
            }
            let mut out: Vec<String> = vec![];
            for path in list {
                let path = path.as_str().unwrap_or_default().trim();
                if path.is_empty() {
                    continue;
                }
                if path.contains('?') {
                    return Err(format!("{path}: an allowed path can't hold a query."));
                }
                clean_path(path).map_err(|e| format!("{path}: {e}"))?;
                if !out.iter().any(|p| p == path) {
                    out.push(path.to_owned());
                }
            }
            out
        }
        Some(_) => return Err("paths must be a list.".into()),
    };
    if paths.is_empty() {
        return Err("Allow at least one path, or / for all of them.".into());
    }
    let approval = text(body, "approval", &old.approval, 8, false)?;
    if !POLICIES.contains(&approval.as_str()) {
        return Err("approval must be writes, always or never.".into());
    }
    let enabled = match body.get("enabled") {
        None => old.enabled,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err("enabled must be true or false.".into()),
    };
    Ok(Connection { id: old.id.clone(), slug: slug(&name), name, note, url, headers, methods, paths, approval, enabled })
}

/// An approval card for a connection call that the server saw go out, and whether the user approved it.
struct Grant {
    call: Value,
    approved: bool,
    at: Instant,
}

#[derive(Clone)]
pub struct Connections {
    store: Option<Arc<Store>>,
    grants: Arc<Mutex<HashMap<String, Grant>>>,
    client: reqwest::Client,
}

impl Default for Connections {
    fn default() -> Self {
        Self::new(None)
    }
}

/// The call an approval card is for, in the form the request to the server is compared with.
fn call_key(connection: &str, method: &str, path: &str, body: &Value) -> Value {
    json!({ "connection": connection, "method": method.to_ascii_uppercase(), "path": path, "body": body })
}

impl Connections {
    pub fn new(store: Option<Arc<Store>>) -> Self {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .build()
            .expect("a plain HTTP client always builds");
        Self { store, grants: Arc::default(), client }
    }

    fn store(&self) -> Result<&Store, JsonResponse> {
        self.store.as_deref().ok_or_else(|| {
            fail(Status::ServiceUnavailable, "Connections are saved in Jammy's database. Set JAMMY_DATA_DIR (the Docker image does) and restart.")
        })
    }

    fn all(&self) -> rusqlite::Result<Vec<Connection>> {
        let Some(store) = &self.store else { return Ok(vec![]) };
        let conn = store.conn();
        let mut statement = conn.prepare(&format!("SELECT {COLUMNS} FROM connections ORDER BY created, id"))?;
        let rows = statement.query_map([], connection_from)?;
        rows.collect()
    }

    fn get(&self, id: &str) -> Result<Connection, JsonResponse> {
        let store = self.store()?;
        if !valid_token(id) {
            return Err(fail(Status::NotFound, "No such connection."));
        }
        store
            .conn()
            .query_row(&format!("SELECT {COLUMNS} FROM connections WHERE id = ?1"), [id], connection_from)
            .optional()
            .map_err(broken)?
            .ok_or_else(|| fail(Status::NotFound, "No such connection."))
    }

    fn by_slug(&self, slug: &str) -> Result<Option<Connection>, JsonResponse> {
        let store = self.store()?;
        store
            .conn()
            .query_row(&format!("SELECT {COLUMNS} FROM connections WHERE slug = ?1"), [slug], connection_from)
            .optional()
            .map_err(broken)
    }

    fn save(&self, connection: &Connection, new: bool) -> Result<(), JsonResponse> {
        let store = self.store()?;
        let conn = store.conn();
        let taken: Option<String> = conn
            .query_row("SELECT name FROM connections WHERE slug = ?1 AND id != ?2", params![connection.slug, connection.id], |r| r.get(0))
            .optional()
            .map_err(broken)?;
        if let Some(other) = taken {
            return Err(fail(Status::Conflict, format!("{other} already uses the name {}. Choose another name.", connection.slug)));
        }
        let values = params![
            connection.id,
            connection.name,
            connection.slug,
            connection.note,
            connection.url,
            Value::Object(connection.headers.clone()).to_string(),
            json!(connection.methods).to_string(),
            json!(connection.paths).to_string(),
            connection.approval,
            connection.enabled,
        ];
        let done = if new {
            let count: i64 = conn.query_row("SELECT COUNT(*) FROM connections", [], |r| r.get(0)).map_err(broken)?;
            if count >= MAX_CONNECTIONS {
                return Err(fail(Status::Conflict, format!("Jammy takes at most {MAX_CONNECTIONS} connections.")));
            }
            conn.execute(
                &format!("INSERT INTO connections ({COLUMNS}, created) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, strftime('%s','now'))"),
                values,
            )
        } else {
            conn.execute(
                "UPDATE connections SET name = ?2, slug = ?3, note = ?4, url = ?5, headers = ?6, methods = ?7, paths = ?8, approval = ?9,
                 enabled = ?10 WHERE id = ?1",
                values,
            )
        };
        done.map(drop).map_err(broken)
    }

    /// The request body for the workspace: the page's own `connections` removed and the enabled ones added, without
    /// their URLs or secrets.
    pub fn apply(&self, body: Vec<u8>) -> Vec<u8> {
        let listed: Vec<Value> = self.all().unwrap_or_default().iter().filter(|c| c.enabled).map(Connection::public).collect();
        let Ok(Value::Object(mut object)) = serde_json::from_slice::<Value>(&body) else {
            return body;
        };
        if listed.is_empty() && !object.contains_key("connections") {
            return body;
        }
        object.remove("connections");
        if !listed.is_empty() {
            object.insert("connections".into(), Value::Array(listed));
        }
        serde_json::to_vec(&Value::Object(object)).unwrap_or(body)
    }

    /// Follows an `approval` event from the workspace (`data: {...}`): a card for a connection call is remembered with
    /// the exact call it shows, until the user answers it.
    pub fn note_card(&self, payload: &str) {
        let Some(data) = payload.strip_prefix("data: ").and_then(|d| serde_json::from_str::<Value>(d).ok()) else { return };
        let (Some(id), Some("call_connection")) = (data["id"].as_str(), data["tool"].as_str()) else { return };
        let args = &data["args"];
        let (Some(connection), Some(method), Some(path)) = (args["connection"].as_str(), args["method"].as_str(), args["path"].as_str()) else {
            return;
        };
        let call = call_key(connection, method, path, &args["body"]);
        let mut grants = self.grants.lock().unwrap();
        grants.retain(|_, grant| grant.at.elapsed() < Duration::from_secs(GRANT_SECONDS + 13 * 3600));
        if grants.len() < MAX_GRANTS {
            grants.insert(id.to_owned(), Grant { call, approved: false, at: Instant::now() });
        }
    }

    /// Follows the user's answer to a card (`{"id", "choice"}`) as it is passed to the workspace.
    pub fn note_answer(&self, body: &[u8]) {
        let Ok(answer) = serde_json::from_slice::<Value>(body) else { return };
        let Some(id) = answer["id"].as_str() else { return };
        let mut grants = self.grants.lock().unwrap();
        if answer["choice"] == "once" {
            if let Some(grant) = grants.get_mut(id) {
                grant.approved = true;
                grant.at = Instant::now();
            }
        } else {
            grants.remove(id);
        }
    }

    /// Drops the card an answer was for, when the answer didn't reach the workspace.
    pub fn forget(&self, body: &[u8]) {
        if let Some(id) = serde_json::from_slice::<Value>(body).ok().and_then(|a| a["id"].as_str().map(str::to_owned)) {
            self.grants.lock().unwrap().remove(&id);
        }
    }

    /// Uses up an approval for exactly this call. False when there is none.
    fn take_grant(&self, id: &str, call: &Value) -> bool {
        let mut grants = self.grants.lock().unwrap();
        let ok = grants
            .get(id)
            .is_some_and(|grant| grant.approved && grant.at.elapsed() < Duration::from_secs(GRANT_SECONDS) && grant.call == *call);
        if ok {
            grants.remove(id);
        }
        ok
    }

    /// Makes the call and returns what the agent sees, with every secret hidden.
    async fn send(&self, connection: &Connection, method: &str, path: &str, body: &Value, content_type: Option<&str>) -> Result<Value, String> {
        let secrets = connection.secrets();
        let url = format!("{}{path}", connection.url);
        let method = reqwest::Method::from_bytes(method.as_bytes()).map_err(|_| "Unknown method.".to_owned())?;
        let mut request = self.client.request(method, &url);
        request = match body {
            Value::Null => request,
            Value::String(text) => request.header("Content-Type", content_type.unwrap_or("text/plain; charset=utf-8")).body(text.clone()),
            other => request.header("Content-Type", content_type.unwrap_or("application/json")).body(other.to_string()),
        };
        for (name, value) in &connection.headers {
            request = request.header(name.as_str(), value.as_str().unwrap_or_default());
        }
        let mut response = request.send().await.map_err(|e| scrub(&format!("The request failed: {}", describe(&e)), &secrets))?;
        let status = response.status();
        let kind = response.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_owned();
        let location = response.headers().get("location").and_then(|v| v.to_str().ok()).map(str::to_owned);
        let mut bytes: Vec<u8> = vec![];
        let mut truncated = false;
        while let Some(chunk) = response.chunk().await.map_err(|e| scrub(&format!("The response broke off: {}", describe(&e)), &secrets))? {
            bytes.extend_from_slice(&chunk);
            if bytes.len() > MAX_RESPONSE {
                bytes.truncate(MAX_RESPONSE);
                truncated = true;
                break;
            }
        }
        let text = match std::str::from_utf8(&bytes) {
            Ok(text) => scrub(text, &secrets),
            // Cut mid-character: keep what is whole.
            Err(e) if truncated && e.error_len().is_none() => scrub(std::str::from_utf8(&bytes[..e.valid_up_to()]).unwrap_or_default(), &secrets),
            Err(_) => format!("({} bytes of binary data, not shown)", bytes.len()),
        };
        let mut out = json!({ "status": status.as_u16(), "content_type": scrub(&kind, &secrets), "body": text, "truncated": truncated });
        if let Some(location) = location.filter(|_| status.is_redirection()) {
            out["location"] = json!(scrub(&location, &secrets));
        }
        Ok(out)
    }
}

/// A request error without the URL, which reqwest puts in its message.
fn describe(error: &reqwest::Error) -> String {
    let mut text = if error.is_timeout() {
        "it didn't answer in time".to_owned()
    } else if error.is_connect() {
        "it couldn't connect".to_owned()
    } else {
        String::new()
    };
    let mut source = std::error::Error::source(error);
    while let Some(inner) = source {
        text = if text.is_empty() { inner.to_string() } else { format!("{text} ({inner})") };
        source = inner.source();
        if text.len() > 300 {
            break;
        }
    }
    if text.is_empty() {
        text = "it failed".into();
    }
    text
}

fn broken(error: impl std::fmt::Display) -> JsonResponse {
    fail(Status::InternalServerError, format!("The connections list failed: {error}"))
}

#[get("/")]
pub fn list(connections: &State<Connections>) -> JsonResponse {
    let result = || {
        let all = connections.all().map_err(broken)?;
        Ok(reply(Status::Ok, json!({ "connections": all.iter().map(Connection::view).collect::<Vec<_>>(), "can_save": connections.store.is_some() })))
    };
    result().unwrap_or_else(|e: JsonResponse| e)
}

#[post("/", data = "<data>")]
pub async fn create(data: Data<'_>, connections: &State<Connections>) -> JsonResponse {
    let result = async {
        connections.store()?;
        let body = json_body(data).await?;
        let connection = read_connection(&body, None).map_err(|e| fail(Status::BadRequest, e))?;
        connections.save(&connection, true)?;
        Ok(reply(Status::Created, connection.view()))
    };
    result.await.unwrap_or_else(|e: JsonResponse| e)
}

#[patch("/<id>", data = "<data>")]
pub async fn update(id: &str, data: Data<'_>, connections: &State<Connections>) -> JsonResponse {
    let result = async {
        let old = connections.get(id)?;
        let body = json_body(data).await?;
        let connection = read_connection(&body, Some(&old)).map_err(|e| fail(Status::BadRequest, e))?;
        connections.save(&connection, false)?;
        Ok(reply(Status::Ok, connection.view()))
    };
    result.await.unwrap_or_else(|e: JsonResponse| e)
}

#[delete("/<id>")]
pub fn remove(id: &str, connections: &State<Connections>) -> JsonResponse {
    let result = || {
        let connection = connections.get(id)?;
        connections.store()?.conn().execute("DELETE FROM connections WHERE id = ?1", [&connection.id]).map_err(broken)?;
        Ok(reply(Status::Ok, json!({ "deleted": connection.id })))
    };
    result().unwrap_or_else(|e: JsonResponse| e)
}

/// Sends a GET to the first allowed path, so the page can show whether the address and secrets work.
#[post("/<id>/test")]
pub async fn test(id: &str, connections: &State<Connections>) -> JsonResponse {
    let result = async {
        let connection = connections.get(id)?;
        let path = connection.paths.first().cloned().unwrap_or_else(|| "/".into());
        Ok(match connections.send(&connection, "GET", &path, &Value::Null, None).await {
            Ok(answer) => {
                let status = answer["status"].as_u64().unwrap_or(0);
                reply(Status::Ok, json!({ "ok": (200..300).contains(&status), "path": path, "status": status }))
            }
            Err(error) => reply(Status::Ok, json!({ "ok": false, "path": path, "error": error })),
        })
    };
    result.await.unwrap_or_else(|e: JsonResponse| e)
}

/// The agent's call, from the workspace: `{method, path, body?, content_type?, approval?}`.
#[post("/<slug>/request", data = "<data>")]
pub async fn request(_access: Access, slug: &str, data: Data<'_>, connections: &State<Connections>) -> JsonResponse {
    let result = async {
        let body = json_body(data).await?;
        let refuse = |message: &str| fail(Status::Forbidden, message);
        let connection = connections
            .by_slug(slug)?
            .filter(|c| c.enabled)
            .ok_or_else(|| fail(Status::NotFound, format!("There is no connection named {slug}.")))?;
        let method = body["method"].as_str().unwrap_or("GET").to_ascii_uppercase();
        if !connection.methods.contains(&method) {
            return Err(refuse(&format!("{} only allows {}.", connection.name, connection.methods.join(", "))));
        }
        let path = body["path"].as_str().unwrap_or_default();
        clean_path(path).map_err(|e| fail(Status::BadRequest, e))?;
        if !allowed(path, &connection.paths) {
            return Err(refuse(&format!("{} only allows paths under {}.", connection.name, connection.paths.join(", "))));
        }
        let content_type = match &body["content_type"] {
            Value::String(kind) if kind.len() <= 100 && !kind.chars().any(char::is_control) => Some(kind.as_str()),
            Value::Null => None,
            _ => return Err(fail(Status::BadRequest, "content_type must be one short line.")),
        };
        if connection.needs_approval(&method) {
            let call = call_key(&connection.slug, &method, path, &body["body"]);
            let approved = body["approval"].as_str().is_some_and(|id| connections.take_grant(id, &call));
            if !approved {
                return Err(refuse(&format!("{method} calls to {} need the user's approval on a card in the chat first.", connection.name)));
            }
        }
        let answer = connections.send(&connection, &method, path, &body["body"], content_type).await.map_err(|e| fail(Status::BadGateway, e))?;
        Ok(reply(Status::Ok, answer))
    };
    result.await.unwrap_or_else(|e: JsonResponse| e)
}

#[cfg(test)]
mod tests;
