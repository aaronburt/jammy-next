use reqwest::{Client, Response};
use rocket::data::{Data, ToByteUnit};
use rocket::http::Status;
use rocket::response::content::RawJson;
use rocket::State;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

use super::mcp::Mcp;
use super::safety::Safety;
use super::{env_var, valid_token};

pub struct Workspace {
    url: String,
    token: String,
    client: Client,
    safety: Safety,
    mcp: Mcp,
}

impl Workspace {
    pub fn new(url: &str, token: &str) -> Self {
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(120))
            .build()
            .expect("a plain HTTP client always builds");
        Self { url: url.trim_end_matches('/').to_owned(), token: token.to_owned(), client, safety: Safety::default(), mcp: Mcp::default() }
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

    pub fn accepts(&self, header: &str) -> bool {
        let expected = format!("Bearer {}", self.token);
        header.len() == expected.len() && header.bytes().zip(expected.bytes()).fold(0, |diff, (a, b)| diff | (a ^ b)) == 0
    }

    pub async fn reply(&self, body: Vec<u8>) -> reqwest::Result<Response> {
        self.post("/reply", self.mcp.apply(self.safety.apply(body))).send().await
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
        .post("/complete", body.into_inner())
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
