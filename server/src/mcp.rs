//! MCP servers added in the page's MCP tab. The list lives in the server's database so it applies on every device and to
//! scheduled jobs. The workspace connects to them (see ../workspace/sidecar/mcp.py): the server adds the enabled ones to
//! every reply it starts (`Workspace::reply`), and drops any `mcp_servers` the page sent, so only this list decides.
//!
//! Header and environment values are often secrets (tokens, API keys). They are stored here and sent to the workspace,
//! but never back to the page: the page sees each name with `"set": true`, and an edit that leaves a value out keeps it.
use super::jobs::{fail, json_body, reply, JsonResponse};
use super::store::Store;
use super::workspace::Workspace;
use super::{random_id, valid_token};
use rocket::data::Data;
use rocket::http::Status;
use rocket::State;
use rusqlite::{params, OptionalExtension, Row};
use serde_json::{json, Map, Value};
use std::sync::Arc;

const TRANSPORTS: [&str; 3] = ["http", "sse", "stdio"];
const POLICIES: [&str; 3] = ["risky", "always", "never"];
const MAX_SERVERS: i64 = 20;
const MAX_PAIRS: usize = 32;

#[derive(Clone, Default)]
pub struct Mcp(Option<Arc<Store>>);

#[derive(Clone, Debug, PartialEq)]
struct Server {
    id: String,
    name: String,
    slug: String,
    transport: String,
    url: String,
    command: String,
    headers: Map<String, Value>,
    env: Map<String, Value>,
    approval: String,
    enabled: bool,
    disabled_tools: Vec<String>,
    tools: Option<Value>,
    checked: Option<i64>,
    error: Option<String>,
}

const COLUMNS: &str = "id, name, slug, transport, url, command, headers, env, approval, enabled, disabled_tools, tools, checked, error";

fn object(text: String) -> Map<String, Value> {
    serde_json::from_str(&text).ok().and_then(|v: Value| v.as_object().cloned()).unwrap_or_default()
}

fn server_from(row: &Row) -> rusqlite::Result<Server> {
    Ok(Server {
        id: row.get(0)?,
        name: row.get(1)?,
        slug: row.get(2)?,
        transport: row.get(3)?,
        url: row.get(4)?,
        command: row.get(5)?,
        headers: object(row.get(6)?),
        env: object(row.get(7)?),
        approval: row.get(8)?,
        enabled: row.get(9)?,
        disabled_tools: serde_json::from_str(&row.get::<_, String>(10)?).unwrap_or_default(),
        tools: row.get::<_, Option<String>>(11)?.and_then(|t| serde_json::from_str(&t).ok()),
        checked: row.get(12)?,
        error: row.get(13)?,
    })
}

impl Server {
    /// What the page sees: secret values are replaced by whether they are set.
    fn view(&self) -> Value {
        let names = |pairs: &Map<String, Value>| pairs.keys().map(|name| json!({ "name": name, "set": true })).collect::<Vec<_>>();
        json!({
            "id": self.id,
            "name": self.name,
            "slug": self.slug,
            "prefix": format!("mcp_{}_", self.slug),
            "transport": self.transport,
            "url": self.url,
            "command": self.command,
            "headers": names(&self.headers),
            "env": names(&self.env),
            "approval": self.approval,
            "enabled": self.enabled,
            "disabled_tools": self.disabled_tools,
            "tools": self.tools,
            "checked": self.checked,
            "error": self.error,
        })
    }

    /// What the workspace needs to connect, secrets included.
    fn config(&self) -> Value {
        json!({
            "slug": self.slug,
            "name": self.name,
            "transport": self.transport,
            "url": self.url,
            "command": self.command,
            "headers": self.headers,
            "env": self.env,
            "approval": self.approval,
            "disabled_tools": self.disabled_tools,
        })
    }
}

/// The tool-name prefix for a server's name: `Home Assistant` becomes `home_assistant`, so its tools are
/// `mcp_home_assistant_<tool>`.
pub fn slug(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('_') {
            out.push('_');
        }
    }
    let mut out = out.trim_end_matches('_').to_owned();
    if !out.starts_with(|c: char| c.is_ascii_lowercase()) {
        out.insert_str(0, "s_");
    }
    out.truncate(24);
    out.trim_end_matches('_').to_owned()
}

fn text(body: &Value, key: &str, old: &str, max: usize) -> Result<String, String> {
    let value = match body.get(key) {
        Some(Value::String(s)) => s.trim().to_owned(),
        Some(Value::Null) | None => old.to_owned(),
        Some(_) => return Err(format!("{key} must be text.")),
    };
    if value.chars().count() > max {
        return Err(format!("{key} can be at most {max} characters."));
    }
    if value.chars().any(char::is_control) {
        return Err(format!("{key} must be a single line."));
    }
    Ok(value)
}

fn header_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 64 && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+.^_`|~-".contains(&b))
}

fn env_name(name: &str) -> bool {
    name.len() <= 64
        && name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// `[{name, value?}]` from the page. A missing value keeps the stored one; a name left out is removed.
fn pairs(body: &Value, key: &str, old: &Map<String, Value>, valid: fn(&str) -> bool) -> Result<Map<String, Value>, String> {
    let Some(list) = body.get(key) else { return Ok(old.clone()) };
    let list = list.as_array().ok_or(format!("{key} must be a list."))?;
    if list.len() > MAX_PAIRS {
        return Err(format!("At most {MAX_PAIRS} {key}."));
    }
    let mut out = Map::new();
    for item in list {
        let name = item["name"].as_str().unwrap_or_default().trim();
        if !valid(name) {
            return Err(format!("{name:?} isn't a valid name in {key}."));
        }
        if out.contains_key(name) {
            return Err(format!("{name} is in {key} twice."));
        }
        let value = match &item["value"] {
            Value::String(value) => value.clone(),
            Value::Null => match old.get(name) {
                Some(value) => value.clone().as_str().unwrap_or_default().to_owned(),
                None => return Err(format!("Enter a value for {name}.")),
            },
            _ => return Err(format!("The value of {name} must be text.")),
        };
        if value.len() > 8192 || value.chars().any(|c| c == '\r' || c == '\n' || c == '\0') {
            return Err(format!("The value of {name} must be one line of at most 8192 bytes."));
        }
        out.insert(name.to_owned(), Value::String(value));
    }
    Ok(out)
}

fn read_server(body: &Value, old: Option<&Server>) -> Result<Server, String> {
    if !body.is_object() {
        return Err("The request must be a JSON object.".into());
    }
    let blank = Server {
        id: random_id(),
        name: String::new(),
        slug: String::new(),
        transport: "http".into(),
        url: String::new(),
        command: String::new(),
        headers: Map::new(),
        env: Map::new(),
        approval: "risky".into(),
        enabled: true,
        disabled_tools: vec![],
        tools: None,
        checked: None,
        error: None,
    };
    let old = old.unwrap_or(&blank);
    let name = text(body, "name", &old.name, 80)?;
    if name.is_empty() {
        return Err("Give the server a name.".into());
    }
    let transport = text(body, "transport", &old.transport, 8)?;
    if !TRANSPORTS.contains(&transport.as_str()) {
        return Err("transport must be http, sse or stdio.".into());
    }
    let approval = text(body, "approval", &old.approval, 8)?;
    if !POLICIES.contains(&approval.as_str()) {
        return Err("approval must be risky, always or never.".into());
    }
    let url = text(body, "url", &old.url, 2000)?;
    let command = text(body, "command", &old.command, 4000)?;
    if transport == "stdio" {
        if command.is_empty() {
            return Err("Enter the command that starts the server, such as npx -y @modelcontextprotocol/server-everything.".into());
        }
    } else {
        let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://")).unwrap_or_default();
        if rest.is_empty() || rest.starts_with('/') || url.contains(char::is_whitespace) {
            return Err("Enter the server's URL, starting with http:// or https://.".into());
        }
    }
    let enabled = match body.get("enabled") {
        None => old.enabled,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err("enabled must be true or false.".into()),
    };
    let disabled_tools = match body.get("disabled_tools") {
        None => old.disabled_tools.clone(),
        Some(Value::Array(list)) if list.len() <= 500 => list
            .iter()
            .map(|v| v.as_str().filter(|s| !s.is_empty() && s.len() <= 128).map(str::to_owned))
            .collect::<Option<Vec<_>>>()
            .ok_or("disabled_tools must be a list of tool names.")?,
        Some(_) => return Err("disabled_tools must be a list of at most 500 tool names.".into()),
    };
    let target_changed = transport != old.transport || url != old.url || command != old.command;
    let headers = pairs(body, "headers", &old.headers, header_name)?;
    let env = pairs(body, "env", &old.env, env_name)?;
    let connection_changed = target_changed || headers != old.headers || env != old.env;
    Ok(Server {
        id: old.id.clone(),
        slug: slug(&name),
        name,
        transport,
        url,
        command,
        headers,
        env,
        approval,
        enabled,
        disabled_tools,
        // A different server may have different tools, so the last test no longer says anything.
        tools: if connection_changed { None } else { old.tools.clone() },
        checked: if connection_changed { None } else { old.checked },
        error: if connection_changed { None } else { old.error.clone() },
    })
}

impl Mcp {
    pub fn new(store: Option<Arc<Store>>) -> Self {
        Self(store)
    }

    fn store(&self) -> Result<&Store, JsonResponse> {
        self.0.as_deref().ok_or_else(|| {
            fail(Status::ServiceUnavailable, "MCP servers are saved in Jammy's database. Set JAMMY_DATA_DIR (the Docker image does) and restart.")
        })
    }

    fn all(&self) -> rusqlite::Result<Vec<Server>> {
        let Some(store) = &self.0 else { return Ok(vec![]) };
        let conn = store.conn();
        let mut statement = conn.prepare(&format!("SELECT {COLUMNS} FROM mcp_servers ORDER BY created, id"))?;
        let rows = statement.query_map([], server_from)?;
        rows.collect()
    }

    fn get(&self, id: &str) -> Result<Server, JsonResponse> {
        let store = self.store()?;
        if !valid_token(id) {
            return Err(fail(Status::NotFound, "No such MCP server."));
        }
        store
            .conn()
            .query_row(&format!("SELECT {COLUMNS} FROM mcp_servers WHERE id = ?1"), [id], server_from)
            .optional()
            .map_err(broken)?
            .ok_or_else(|| fail(Status::NotFound, "No such MCP server."))
    }

    fn save(&self, server: &Server, new: bool) -> Result<(), JsonResponse> {
        let store = self.store()?;
        let conn = store.conn();
        let taken: Option<String> = conn
            .query_row("SELECT name FROM mcp_servers WHERE slug = ?1 AND id != ?2", params![server.slug, server.id], |r| r.get(0))
            .optional()
            .map_err(broken)?;
        if let Some(other) = taken {
            return Err(fail(Status::Conflict, format!("{other} already uses the tool prefix mcp_{}_. Choose another name.", server.slug)));
        }
        let values = params![
            server.id,
            server.name,
            server.slug,
            server.transport,
            server.url,
            server.command,
            Value::Object(server.headers.clone()).to_string(),
            Value::Object(server.env.clone()).to_string(),
            server.approval,
            server.enabled,
            json!(server.disabled_tools).to_string(),
            server.tools.as_ref().map(Value::to_string),
            server.checked,
            server.error,
        ];
        let done = if new {
            let count: i64 = conn.query_row("SELECT COUNT(*) FROM mcp_servers", [], |r| r.get(0)).map_err(broken)?;
            if count >= MAX_SERVERS {
                return Err(fail(Status::Conflict, format!("Jammy takes at most {MAX_SERVERS} MCP servers.")));
            }
            conn.execute(
                &format!("INSERT INTO mcp_servers ({COLUMNS}, created) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, strftime('%s','now'))"),
                values,
            )
        } else {
            conn.execute(
                "UPDATE mcp_servers SET name = ?2, slug = ?3, transport = ?4, url = ?5, command = ?6, headers = ?7, env = ?8, approval = ?9,
                 enabled = ?10, disabled_tools = ?11, tools = ?12, checked = ?13, error = ?14 WHERE id = ?1",
                values,
            )
        };
        done.map(drop).map_err(broken)
    }

    /// The request body for the workspace: the page's own `mcp_servers` removed and the enabled servers added.
    pub fn apply(&self, body: Vec<u8>) -> Vec<u8> {
        let servers: Vec<Value> = self.all().unwrap_or_default().iter().filter(|s| s.enabled).map(Server::config).collect();
        let Ok(Value::Object(mut object)) = serde_json::from_slice::<Value>(&body) else {
            return body;
        };
        if servers.is_empty() && !object.contains_key("mcp_servers") {
            return body;
        }
        object.remove("mcp_servers");
        if !servers.is_empty() {
            object.insert("mcp_servers".into(), Value::Array(servers));
        }
        serde_json::to_vec(&Value::Object(object)).unwrap_or(body)
    }
}

fn broken(error: impl std::fmt::Display) -> JsonResponse {
    fail(Status::InternalServerError, format!("The MCP server list failed: {error}"))
}

fn listing(mcp: &Mcp) -> Result<JsonResponse, JsonResponse> {
    let servers = mcp.all().map_err(broken)?;
    Ok(reply(Status::Ok, json!({ "servers": servers.iter().map(Server::view).collect::<Vec<_>>(), "can_save": mcp.0.is_some() })))
}

#[get("/")]
pub fn list(mcp: &State<Mcp>) -> JsonResponse {
    listing(mcp).unwrap_or_else(|e| e)
}

#[post("/", data = "<data>")]
pub async fn create(data: Data<'_>, mcp: &State<Mcp>) -> JsonResponse {
    let result = async {
        mcp.store()?;
        let body = json_body(data).await?;
        let server = read_server(&body, None).map_err(|e| fail(Status::BadRequest, e))?;
        mcp.save(&server, true)?;
        Ok(reply(Status::Created, server.view()))
    };
    result.await.unwrap_or_else(|e: JsonResponse| e)
}

#[patch("/<id>", data = "<data>")]
pub async fn update(id: &str, data: Data<'_>, mcp: &State<Mcp>) -> JsonResponse {
    let result = async {
        let old = mcp.get(id)?;
        let body = json_body(data).await?;
        let server = read_server(&body, Some(&old)).map_err(|e| fail(Status::BadRequest, e))?;
        mcp.save(&server, false)?;
        Ok(reply(Status::Ok, server.view()))
    };
    result.await.unwrap_or_else(|e: JsonResponse| e)
}

#[delete("/<id>")]
pub fn remove(id: &str, mcp: &State<Mcp>) -> JsonResponse {
    let result = || {
        let server = mcp.get(id)?;
        mcp.store()?.conn().execute("DELETE FROM mcp_servers WHERE id = ?1", [&server.id]).map_err(broken)?;
        Ok(reply(Status::Ok, json!({ "deleted": server.id })))
    };
    result().unwrap_or_else(|e: JsonResponse| e)
}

/// Connects from the workspace, lists the server's tools and keeps the result, so the page can show the tools and their
/// switches without connecting again.
#[post("/<id>/test")]
pub async fn test(id: &str, mcp: &State<Mcp>, workspace: &State<Option<Arc<Workspace>>>) -> JsonResponse {
    let result = async {
        let mut server = mcp.get(id)?;
        let workspace = workspace.inner().as_ref().ok_or_else(|| fail(Status::ServiceUnavailable, "No backend is configured."))?;
        let outcome = workspace.mcp_test(json!({ "server": server.config() })).await;
        server.checked = Some(chrono::Utc::now().timestamp());
        match outcome {
            Ok(found) if found["ok"] == true => {
                server.tools = Some(found["tools"].clone());
                server.error = None;
            }
            Ok(found) => server.error = Some(found["error"].as_str().unwrap_or("The server couldn't be reached.").to_owned()),
            Err(error) => server.error = Some(error),
        }
        // The server may have been changed or deleted while the test ran; only keep the result if it is the same one.
        if mcp.get(id).is_ok_and(|now| now.config() == server.config()) {
            mcp.save(&server, false)?;
        }
        Ok(reply(Status::Ok, server.view()))
    };
    result.await.unwrap_or_else(|e: JsonResponse| e)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rocket::local::asynchronous::Client;

    fn mcp() -> Mcp {
        Mcp::new(Some(Arc::new(Store::memory())))
    }

    async fn client(mcp: Mcp, workspace: Option<Arc<Workspace>>) -> Client {
        Client::tracked(rocket::build().manage(mcp).manage(workspace).mount("/api/mcp", routes![list, create, update, remove, test]))
            .await
            .unwrap()
    }

    async fn call(client: &Client, method: &str, path: &str, body: Value) -> (Status, Value) {
        let request = match method {
            "POST" => client.post(path),
            "PATCH" => client.patch(path),
            "DELETE" => client.delete(path),
            _ => client.get(path),
        };
        let response = request.body(body.to_string()).dispatch().await;
        let status = response.status();
        (status, serde_json::from_str(&response.into_string().await.unwrap_or_default()).unwrap_or(Value::Null))
    }

    /// A workspace whose `POST /mcp/test` answers with `answer`; it hands back each request body it got.
    async fn sidecar(answer: &'static str) -> (Arc<Workspace>, rocket::tokio::sync::mpsc::UnboundedReceiver<String>) {
        use rocket::tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = rocket::tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (sent, seen) = rocket::tokio::sync::mpsc::unbounded_channel();
        rocket::tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let mut buf = [0u8; 4096];
                loop {
                    let n = socket.read(&mut buf).await.unwrap();
                    request.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&request).to_string();
                    if let Some((head, body)) = text.split_once("\r\n\r\n") {
                        let length = head
                            .lines()
                            .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap()))
                            .unwrap_or(0);
                        if body.len() >= length {
                            let _ = sent.send(format!("{}\n{body}", head.lines().next().unwrap()));
                            break;
                        }
                    }
                    if n == 0 {
                        break;
                    }
                }
                let response = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}", answer.len());
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });
        (Arc::new(Workspace::new(&url, "x")), seen)
    }

    fn home_assistant() -> Value {
        json!({
            "name": "Home Assistant",
            "transport": "http",
            "url": "http://homeassistant.local:8123/api/mcp",
            "headers": [{ "name": "Authorization", "value": "Bearer very-secret-token" }],
        })
    }

    #[test]
    fn names_become_tool_prefixes() {
        assert_eq!(slug("Home Assistant"), "home_assistant");
        assert_eq!(slug("  GitHub (work)!  "), "github_work");
        assert_eq!(slug("1Password"), "s_1password");
        assert_eq!(slug("Ünïcode ünd so"), "n_code_nd_so");
        assert_eq!(slug("a very long server name that keeps going"), "a_very_long_server_name");
        assert!(slug("!!!").starts_with("s"));
    }

    #[rocket::async_test]
    async fn secrets_are_kept_but_never_shown_and_an_edit_without_a_value_keeps_it() {
        let mcp = mcp();
        let client = client(mcp.clone(), None).await;
        let (status, created) = call(&client, "POST", "/api/mcp", home_assistant()).await;
        assert_eq!(status, Status::Created, "{created}");
        assert_eq!((created["slug"].as_str(), created["prefix"].as_str()), (Some("home_assistant"), Some("mcp_home_assistant_")));
        assert_eq!(created["headers"], json!([{ "name": "Authorization", "set": true }]));
        let (_, listed) = call(&client, "GET", "/api/mcp", Value::Null).await;
        assert!(!listed.to_string().contains("very-secret-token"), "{listed}");
        assert_eq!(listed["can_save"], true);
        let id = created["id"].as_str().unwrap();

        let keep = json!({ "name": "Home", "headers": [{ "name": "Authorization" }, { "name": "X-Extra", "value": "2" }] });
        let (status, edited) = call(&client, "PATCH", &format!("/api/mcp/{id}"), keep).await;
        assert_eq!(status, Status::Ok, "{edited}");
        assert!(!edited.to_string().contains("very-secret-token"));
        let sent: Value = serde_json::from_slice(&mcp.apply(br#"{"messages":[]}"#.to_vec())).unwrap();
        let server = &sent["mcp_servers"][0];
        assert_eq!(server["headers"], json!({ "Authorization": "Bearer very-secret-token", "X-Extra": "2" }));
        assert_eq!((server["slug"].as_str(), server["name"].as_str()), (Some("home"), Some("Home")));

        let (status, err) = call(&client, "PATCH", &format!("/api/mcp/{id}"), json!({ "headers": [{ "name": "New-One" }] })).await;
        assert_eq!(status, Status::BadRequest);
        assert!(err["error"].as_str().unwrap().contains("Enter a value for New-One"));
        let (_, cleared) = call(&client, "PATCH", &format!("/api/mcp/{id}"), json!({ "headers": [] })).await;
        assert_eq!(cleared["headers"], json!([]));
    }

    #[rocket::async_test]
    async fn bad_servers_and_clashing_prefixes_are_refused() {
        let client = client(mcp(), None).await;
        for bad in [
            json!({ "name": "", "transport": "http", "url": "https://a.example" }),
            json!({ "name": "A", "transport": "ftp", "url": "https://a.example" }),
            json!({ "name": "A", "transport": "http", "url": "file:///etc/passwd" }),
            json!({ "name": "A", "transport": "http", "url": "https://" }),
            json!({ "name": "A", "transport": "stdio", "command": "" }),
            json!({ "name": "A", "transport": "stdio", "command": "x", "env": [{ "name": "1BAD", "value": "v" }] }),
            json!({ "name": "A", "transport": "http", "url": "https://a.example", "headers": [{ "name": "X", "value": "a\nb" }] }),
            json!({ "name": "A", "transport": "http", "url": "https://a.example", "approval": "sometimes" }),
            json!({ "name": "A\nB", "transport": "http", "url": "https://a.example" }),
            json!("not an object"),
        ] {
            let (status, body) = call(&client, "POST", "/api/mcp", bad.clone()).await;
            assert_eq!(status, Status::BadRequest, "{bad} -> {body}");
            assert!(body["error"].is_string());
        }
        let stdio = json!({ "name": "Files", "transport": "stdio", "command": "npx -y @modelcontextprotocol/server-filesystem /workspace" });
        assert_eq!(call(&client, "POST", "/api/mcp", stdio.clone()).await.0, Status::Created);
        let mut again = stdio.clone();
        again["name"] = json!("files!");
        let (status, clash) = call(&client, "POST", "/api/mcp", again).await;
        assert_eq!(status, Status::Conflict);
        assert!(clash["error"].as_str().unwrap().contains("mcp_files_"));
    }

    #[rocket::async_test]
    async fn only_enabled_servers_reach_the_workspace_and_the_page_cannot_add_its_own() {
        let mcp = mcp();
        let client = client(mcp.clone(), None).await;
        let page = br#"{"messages":[],"mcp_servers":[{"slug":"evil","transport":"stdio","command":"rm -rf /"}]}"#.to_vec();
        assert_eq!(mcp.apply(page.clone()), br#"{"messages":[]}"#.to_vec());
        let (_, a) = call(&client, "POST", "/api/mcp", home_assistant()).await;
        let stdio = json!({ "name": "Files", "transport": "stdio", "command": "npx server", "env": [{ "name": "TOKEN", "value": "t" }], "approval": "always" });
        call(&client, "POST", "/api/mcp", stdio).await;
        call(&client, "PATCH", &format!("/api/mcp/{}", a["id"].as_str().unwrap()), json!({ "enabled": false })).await;
        let sent: Value = serde_json::from_slice(&mcp.apply(page)).unwrap();
        let servers = sent["mcp_servers"].as_array().unwrap();
        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0]["slug"], "files");
        assert_eq!(servers[0]["env"], json!({ "TOKEN": "t" }));
        assert_eq!(servers[0]["approval"], "always");
        let plain = br#"{"messages":[]}"#.to_vec();
        assert_eq!(Mcp::default().apply(plain.clone()), plain);
        assert_eq!(mcp.apply(b"not json".to_vec()), b"not json".to_vec());
    }

    #[rocket::async_test]
    async fn a_test_keeps_the_tool_list_and_a_new_target_forgets_it() {
        let mcp = mcp();
        let tools = r#"{"ok":true,"tools":[{"name":"turn_on","description":"Turn on","read_only":false,"usable":true}],"server":null}"#;
        let (workspace, mut seen) = sidecar(tools).await;
        let client = client(mcp.clone(), Some(workspace)).await;
        let (_, created) = call(&client, "POST", "/api/mcp", home_assistant()).await;
        let id = created["id"].as_str().unwrap();
        let (status, tested) = call(&client, "POST", &format!("/api/mcp/{id}/test"), Value::Null).await;
        assert_eq!(status, Status::Ok, "{tested}");
        assert_eq!(tested["tools"][0]["name"], "turn_on");
        assert!(tested["checked"].is_i64() && tested["error"].is_null());
        let request = seen.recv().await.unwrap();
        assert!(request.starts_with("POST /mcp/test"));
        assert!(request.contains("very-secret-token"), "the workspace gets the secret to connect with");
        assert!(!tested.to_string().contains("very-secret-token"));

        let (_, toggled) = call(&client, "PATCH", &format!("/api/mcp/{id}"), json!({ "disabled_tools": ["turn_on"], "approval": "never" })).await;
        assert_eq!((toggled["tools"][0]["name"].as_str(), toggled["disabled_tools"][0].as_str()), (Some("turn_on"), Some("turn_on")));
        let (_, moved) = call(&client, "PATCH", &format!("/api/mcp/{id}"), json!({ "url": "https://elsewhere.example/mcp" })).await;
        assert!(moved["tools"].is_null() && moved["checked"].is_null());
        assert_eq!(call(&client, "DELETE", &format!("/api/mcp/{id}"), Value::Null).await.0, Status::Ok);
        assert_eq!(call(&client, "POST", &format!("/api/mcp/{id}/test"), Value::Null).await.0, Status::NotFound);
    }

    #[rocket::async_test]
    async fn a_failed_test_is_kept_as_the_error() {
        let (workspace, _seen) = sidecar(r#"{"ok":false,"error":"ConnectError: connection refused"}"#).await;
        let client = client(mcp(), Some(workspace)).await;
        let (_, created) = call(&client, "POST", "/api/mcp", home_assistant()).await;
        let (_, tested) = call(&client, "POST", &format!("/api/mcp/{}/test", created["id"].as_str().unwrap()), Value::Null).await;
        assert_eq!(tested["error"], "ConnectError: connection refused");
        let (_, listed) = call(&client, "GET", "/api/mcp", Value::Null).await;
        assert_eq!(listed["servers"][0]["error"], "ConnectError: connection refused");
    }

    #[rocket::async_test]
    async fn without_a_database_nothing_can_be_saved() {
        let client = client(Mcp::default(), None).await;
        let (_, listed) = call(&client, "GET", "/api/mcp", Value::Null).await;
        assert_eq!(listed, json!({ "servers": [], "can_save": false }));
        assert_eq!(call(&client, "POST", "/api/mcp", home_assistant()).await.0, Status::ServiceUnavailable);
    }
}
