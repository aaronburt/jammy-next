use reqwest::{Client, Response};
use rocket::data::{Data, ToByteUnit};
use rocket::http::Status;
use rocket::response::content::RawJson;
use rocket::State;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

use super::connections::Connections;
use super::mcp::Mcp;
use super::privacy::Privacy;
use super::safety::Safety;
use super::{env_var, valid_token};

pub struct Workspace {
    url: String,
    token: String,
    client: Client,
    safety: Safety,
    mcp: Mcp,
    privacy: Privacy,
    connections: Connections,
}

impl Workspace {
    pub fn new(url: &str, token: &str) -> Self {
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(120))
            .build()
            .expect("a plain HTTP client always builds");
        Self { url: url.trim_end_matches('/').to_owned(), token: token.to_owned(), client, safety: Safety::default(), mcp: Mcp::default(), privacy: Privacy::default(), connections: Connections::default() }
    }

    pub fn from_env() -> Result<Option<Self>, String> {
        match (env_var("WORKSPACE_URL"), env_var("WORKSPACE_TOKEN")) {
            (None, _) => Ok(None),
            (Some(_), None) => Err("WORKSPACE_URL is set but WORKSPACE_TOKEN is not".into()),
            (Some(url), Some(token)) => Ok(Some(Self::new(&url, &token))),
        }
    }

    /// Adds the saved shell risk choice to every reply this workspace starts (pages and scheduled jobs alike).
    pub fn with_safety(mut self, safety: Safety) -> Self {
        self.safety = safety;
        self
    }

    /// Adds the enabled MCP servers to every reply this workspace starts (pages and scheduled jobs alike).
    pub fn with_mcp(mut self, mcp: Mcp) -> Self {
        self.mcp = mcp;
        self
    }

    /// Adds the privacy shield's details to every request that reaches a model (replies, `/complete`, memory digests).
    pub fn with_privacy(mut self, privacy: Privacy) -> Self {
        self.privacy = privacy;
        self
    }

    /// Adds the enabled connections (names and rules, never their URLs or secrets) to every reply.
    pub fn with_connections(mut self, connections: Connections) -> Self {
        self.connections = connections;
        self
    }

    pub fn connections(&self) -> &Connections {
        &self.connections
    }

    pub fn privacy(&self) -> &Privacy {
        &self.privacy
    }

    pub fn accepts(&self, header: &str) -> bool {
        let expected = format!("Bearer {}", self.token);
        header.len() == expected.len() && header.bytes().zip(expected.bytes()).fold(0, |diff, (a, b)| diff | (a ^ b)) == 0
    }

    pub async fn reply(&self, body: Vec<u8>) -> reqwest::Result<Response> {
        self.post("/reply", self.privacy.apply(self.connections.apply(self.mcp.apply(self.safety.apply(body))))).send().await
    }

    /// The classifier's default mode, threshold and model as the workspace has them (`SHELL_RISK`, `RISK_MODEL_NAME`).
    pub async fn safety(&self) -> Result<Value, reqwest::Error> {
        let text = self
            .client
            .get(format!("{}/safety", self.url))
            .bearer_auth(&self.token)
            .timeout(Duration::from_secs(10))
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?;
        Ok(serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    /// The default model (`MODEL_NAME`) and the models the LiteLLM proxy lists, as `{"default", "models", "error"?}`.
    /// A proxy error comes back in `error` with the default still set, so the page can show both.
    pub async fn models(&self) -> Result<Value, String> {
        let response = self
            .client
            .get(format!("{}/models", self.url))
            .bearer_auth(&self.token)
            .timeout(Duration::from_secs(20))
            .send()
            .await
            .map_err(|e| format!("Jammy can't reach the workspace: {e}"))?;
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        match serde_json::from_str::<Value>(&text) {
            Ok(value) if value.is_object() => Ok(value),
            _ => Err(format!("The workspace returned {}: {}", status.as_u16(), text.chars().take(400).collect::<String>())),
        }
    }

    /// Asks the workspace to connect to one MCP server and list its tools: `{"ok": true, "tools": [...]}` or
    /// `{"ok": false, "error": "..."}`. A stdio server started with npx or uvx may download itself first, hence the wait.
    pub async fn mcp_test(&self, body: Value) -> Result<Value, String> {
        let response = self
            .post("/mcp/test", body.to_string().into_bytes())
            .timeout(Duration::from_secs(150))
            .send()
            .await
            .map_err(|e| format!("Jammy can't reach the workspace: {e}"))?;
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(format!("The workspace returned {}: {}", status.as_u16(), text.chars().take(400).collect::<String>()));
        }
        serde_json::from_str(&text).map_err(|_| "The workspace sent an answer Jammy can't read.".to_owned())
    }

    pub async fn approval(&self, body: Vec<u8>) -> reqwest::Result<Response> {
        self.post("/approval", body).timeout(Duration::from_secs(10)).send().await
    }

    /// Any other call to the workspace: its status and body, or why it couldn't be reached.
    pub async fn call(&self, method: reqwest::Method, path: &str, body: Option<Vec<u8>>, timeout: Duration) -> Result<(u16, String), String> {
        let mut request = self.client.request(method, format!("{}{path}", self.url)).bearer_auth(&self.token).timeout(timeout);
        if let Some(body) = body {
            request = request.header("Content-Type", "application/json").body(body);
        }
        let response = request.send().await.map_err(|e| format!("Jammy can't reach the workspace: {e}"))?;
        let status = response.status().as_u16();
        Ok((status, response.text().await.unwrap_or_default()))
    }

    fn post(&self, path: &str, body: Vec<u8>) -> reqwest::RequestBuilder {
        self.client
            .post(format!("{}{path}", self.url))
            .bearer_auth(&self.token)
            .header("Content-Type", "application/json")
            .body(body)
    }
}

pub fn take_event_block(buffer: &mut Vec<u8>) -> Option<String> {
    let end = buffer.windows(2).position(|w| w == b"\n\n")?;
    let block = String::from_utf8_lossy(&buffer[..end]).into_owned();
    buffer.drain(..end + 2);
    Some(block)
}

pub fn is_keepalive(block: &str) -> bool {
    block.lines().all(|line| line.starts_with(':'))
}

async fn shell_job(
    id: &str,
    method: reqwest::Method,
    workspace: &State<Option<Arc<Workspace>>>,
) -> Result<RawJson<String>, Status> {
    if !valid_token(id) {
        return Err(Status::NotFound);
    }
    let workspace = workspace.inner().as_ref().ok_or(Status::ServiceUnavailable)?;
    let response = workspace
        .client
        .request(method, format!("{}/shell-jobs/{id}", workspace.url))
        .bearer_auth(&workspace.token)
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .map_err(|_| Status::BadGateway)?;
    if !response.status().is_success() {
        return Err(Status::from_code(response.status().as_u16()).unwrap_or(Status::BadGateway));
    }
    response.text().await.map(RawJson).map_err(|_| Status::BadGateway)
}

/// Whether `name` matches a `MODELS_ALLOW` pattern: `*` stands for any run of characters, case is ignored.
fn glob_match(pattern: &str, name: &str) -> bool {
    let (pattern, name) = (pattern.to_lowercase(), name.to_lowercase());
    let mut parts = pattern.split('*');
    let first = parts.next().unwrap_or_default();
    let Some(mut rest) = name.strip_prefix(first) else { return false };
    let parts: Vec<&str> = parts.collect();
    let Some((last, middle)) = parts.split_last() else { return rest.is_empty() };
    for part in middle {
        match rest.find(part) {
            Some(at) => rest = &rest[at + part.len()..],
            None => return false,
        }
    }
    rest.len() >= last.len() && rest.ends_with(last)
}

/// Keeps the names that match one of the comma-separated `MODELS_ALLOW` patterns; an empty setting keeps them all.
fn allowed<'a>(names: Vec<&'a str>, allow: Option<&str>) -> Vec<&'a str> {
    let patterns: Vec<&str> = allow.unwrap_or_default().split(',').map(str::trim).filter(|p| !p.is_empty()).collect();
    if patterns.is_empty() {
        return names;
    }
    names.into_iter().filter(|name| patterns.iter().any(|p| glob_match(p, name))).collect()
}

/// What the model picker offers: `{"default": "...", "models": [...]}`, plus `error` when the proxy failed. With
/// `MODELS_ALLOW` set, only the models matching it are listed. The default (`MODEL_NAME`) is always sent on its own.
/// `router` (`{"model", "routes": [{"name", "model"}]}`) is passed on when auto routing is on.
#[get("/")]
pub async fn models(workspace: &State<Option<Arc<Workspace>>>) -> Result<RawJson<String>, (Status, String)> {
    let workspace = workspace.inner().as_ref().ok_or((Status::ServiceUnavailable, "No backend is configured.".to_owned()))?;
    let value = workspace.models().await.map_err(|e| (Status::BadGateway, e))?;
    let names: Vec<&str> = value["models"].as_array().map(|list| list.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
    let names = allowed(names, env_var("MODELS_ALLOW").as_deref());
    let mut out = json!({ "default": value["default"].as_str().unwrap_or_default(), "models": names });
    if let Some(error) = value["error"].as_str() {
        out["error"] = json!(error);
    }
    if value["router"].is_object() {
        out["router"] = value["router"].clone();
    }
    Ok(RawJson(out.to_string()))
}

/// Whether the optional Camofox browser is answering and when it last restarted, for the page's notice:
/// `{"enabled": false}` without Camofox, else `{"enabled": true, "state", "down_since", "events": [{"at", "text"}]}`.
#[get("/")]
pub async fn browser(workspace: &State<Option<Arc<Workspace>>>) -> Result<RawJson<String>, Status> {
    let workspace = workspace.inner().as_ref().ok_or(Status::ServiceUnavailable)?;
    let response = workspace
        .client
        .get(format!("{}/browser", workspace.url))
        .bearer_auth(&workspace.token)
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .map_err(|_| Status::BadGateway)?;
    if !response.status().is_success() {
        return Err(Status::BadGateway);
    }
    let value: Value = serde_json::from_str(&response.text().await.map_err(|_| Status::BadGateway)?).map_err(|_| Status::BadGateway)?;
    if value["enabled"] != json!(true) {
        return Ok(RawJson(json!({ "enabled": false }).to_string()));
    }
    let events: Vec<Value> = value["events"]
        .as_array()
        .map(|list| {
            list.iter()
                .filter_map(|e| Some(json!({ "at": e["at"].as_i64()?, "text": e["text"].as_str()?.chars().take(300).collect::<String>() })))
                .collect()
        })
        .unwrap_or_default();
    let state = value["state"].as_str().filter(|state| matches!(*state, "ok" | "down")).unwrap_or("unknown");
    Ok(RawJson(json!({ "enabled": true, "state": state, "down_since": value["down_since"].as_i64(), "events": events }).to_string()))
}

#[get("/<id>")]
pub async fn read_shell_job(id: &str, workspace: &State<Option<Arc<Workspace>>>) -> Result<RawJson<String>, Status> {
    shell_job(id, reqwest::Method::GET, workspace).await
}

#[delete("/<id>")]
pub async fn cancel_shell_job(id: &str, workspace: &State<Option<Arc<Workspace>>>) -> Result<RawJson<String>, Status> {
    shell_job(id, reqwest::Method::DELETE, workspace).await
}

#[post("/", data = "<data>")]
pub async fn complete(
    data: Data<'_>,
    workspace: &State<Option<Arc<Workspace>>>,
) -> Result<RawJson<String>, (Status, String)> {
    let Some(workspace) = workspace.inner() else {
        return Err((Status::ServiceUnavailable, "No backend is configured.".into()));
    };
    let body = data
        .open(20.mebibytes())
        .into_bytes()
        .await
        .map_err(|_| (Status::BadRequest, "Unreadable request.".to_owned()))?;
    if !body.is_complete() {
        return Err((Status::PayloadTooLarge, "Request too large.".into()));
    }
    let response = workspace
        .post("/complete", workspace.privacy.apply(body.into_inner()))
        .timeout(Duration::from_secs(120))
        .send()
        .await
        .map_err(|e| (Status::BadGateway, format!("Jammy can't reach the workspace: {e}")))?;
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    if status.is_success() {
        let value: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        Ok(RawJson(json!({ "text": value["text"].as_str().unwrap_or_default() }).to_string()))
    } else {
        let message = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|v| v["error"].as_str().map(str::to_owned))
            .unwrap_or(text);
        Err((Status::BadGateway, message))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn models_allow_keeps_matching_names() {
        let names = vec!["opencode-go/kimi-k2", "opencode-go/kimi-k2.5", "opencode-go/glm-5", "gpt-5.2", "GPT-4o", "kimi-k2"];
        assert_eq!(allowed(names.clone(), None), names);
        assert_eq!(allowed(names.clone(), Some(" , ")), names);
        assert_eq!(allowed(names.clone(), Some("opencode-go/kimi*, gpt-5*")), ["opencode-go/kimi-k2", "opencode-go/kimi-k2.5", "gpt-5.2"]);
        assert_eq!(allowed(names.clone(), Some("gpt-4o,opencode-go/glm-5")), ["opencode-go/glm-5", "GPT-4o"]);
        assert_eq!(allowed(names.clone(), Some("*/*k2*")), ["opencode-go/kimi-k2", "opencode-go/kimi-k2.5"]);
        assert!(glob_match("*", "anything") && glob_match("a*a", "aa") && !glob_match("a*a", "a") && !glob_match("kimi", "kimi-k2"));
    }

    use super::*;

    /// A workspace that answers every request with `status` and `body`, like the sidecar's `GET /models`.
    async fn sidecar(status: &'static str, body: &'static str) -> Arc<Workspace> {
        use rocket::tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = rocket::tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        rocket::tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 2048];
                let _ = socket.read(&mut buf).await;
                let response = format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });
        Arc::new(Workspace::new(&url, "x"))
    }

    async fn get(workspace: Option<Arc<Workspace>>) -> (Status, String) {
        let client = rocket::local::asynchronous::Client::tracked(rocket::build().manage(workspace).mount("/api/models", routes![models]))
            .await
            .unwrap();
        let response = client.get("/api/models").dispatch().await;
        (response.status(), response.into_string().await.unwrap_or_default())
    }

    #[rocket::async_test]
    async fn the_page_gets_the_default_and_the_proxys_models() {
        let (status, body) = get(Some(sidecar("200 OK", r#"{"default":"glm-5","models":["glm-5","kimi-k2"]}"#).await)).await;
        assert_eq!(status, Status::Ok);
        assert_eq!(serde_json::from_str::<Value>(&body).unwrap(), json!({ "default": "glm-5", "models": ["glm-5", "kimi-k2"] }));
    }

    #[rocket::async_test]
    async fn the_auto_routes_are_passed_on_when_routing_is_on() {
        let routes = r#"{"default":"glm-5","models":["glm-5"],"router":{"model":"hy4","routes":[{"name":"private","model":"glm-5"}]}}"#;
        let (_, body) = get(Some(sidecar("200 OK", routes).await)).await;
        let value: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(value["router"], json!({ "model": "hy4", "routes": [{ "name": "private", "model": "glm-5" }] }));
    }

    #[rocket::async_test]
    async fn the_browser_status_is_passed_on_without_extra_fields() {
        let body = r#"{"enabled":true,"state":"down","down_since":1700000000000,"events":[{"at":1690000000000,"text":"Camofox stopped responding.","x":1},{"at":"bad"}],"secret":"no"}"#;
        let client = rocket::local::asynchronous::Client::tracked(
            rocket::build().manage(Some(sidecar("200 OK", body).await)).mount("/api/browser", routes![browser]),
        )
        .await
        .unwrap();
        let response = client.get("/api/browser").dispatch().await;
        assert_eq!(response.status(), Status::Ok);
        let value: Value = serde_json::from_str(&response.into_string().await.unwrap()).unwrap();
        assert_eq!(
            value,
            json!({ "enabled": true, "state": "down", "down_since": 1700000000000i64, "events": [{ "at": 1690000000000i64, "text": "Camofox stopped responding." }] })
        );
    }

    #[rocket::async_test]
    async fn a_proxy_error_comes_through_with_the_default() {
        let (status, body) = get(Some(sidecar("502 Bad Gateway", r#"{"default":"glm-5","models":[],"error":"The model proxy returned 401: bad key"}"#).await)).await;
        assert_eq!(status, Status::Ok);
        let value: Value = serde_json::from_str(&body).unwrap();
        assert_eq!((value["default"].as_str(), value["error"].as_str()), (Some("glm-5"), Some("The model proxy returned 401: bad key")));
        let (status, body) = get(Some(sidecar("401 Unauthorized", "unauthorised").await)).await;
        assert_eq!(status, Status::BadGateway);
        assert!(body.contains("401"));
        assert_eq!(get(None).await.0, Status::ServiceUnavailable);
    }
}
