//! The workspace container's agent sidecar, as the server sees it. The server owns the page and the only public port;
//! the sidecar (see ../workspace) runs the model and its tools inside the Ubuntu workspace and is reachable only from
//! here, with a shared token. Two calls: `reply` streams a chat turn, `complete` is a one-shot helper completion.
use reqwest::{Client, Response};
use rocket::data::{Data, ToByteUnit};
use rocket::http::Status;
use rocket::response::content::RawJson;
use rocket::State;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

use super::valid_token;

pub struct Workspace {
    url: String,
    token: String,
    client: Client,
}

impl Workspace {
    pub fn new(url: &str, token: &str) -> Self {
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(10))
            // The sidecar sends a keepalive every 10 seconds, so a stream that goes quiet this long is stuck.
            .read_timeout(Duration::from_secs(120))
            .build()
            .expect("a plain HTTP client always builds");
        Self { url: url.trim_end_matches('/').to_owned(), token: token.to_owned(), client }
    }

    /// `WORKSPACE_URL` (e.g. http://workspace:9000) and `WORKSPACE_TOKEN`. Neither set means no backend.
    pub fn from_env() -> Result<Option<Self>, String> {
        let var = |name| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
        match (var("WORKSPACE_URL"), var("WORKSPACE_TOKEN")) {
            (None, _) => Ok(None),
            (Some(_), None) => Err("WORKSPACE_URL is set but WORKSPACE_TOKEN is not".into()),
            (Some(url), Some(token)) => Ok(Some(Self::new(&url, &token))),
        }
    }

    /// Whether an `Authorization` header carries the workspace token (the agent's calls back into the server).
    pub fn accepts(&self, header: &str) -> bool {
        let expected = format!("Bearer {}", self.token);
        header.len() == expected.len() && header.bytes().zip(expected.bytes()).fold(0, |diff, (a, b)| diff | (a ^ b)) == 0
    }

    /// Starts a streamed reply.
    pub async fn reply(&self, body: Vec<u8>) -> reqwest::Result<Response> {
        self.post("/reply", body).send().await
    }

    /// Passes the user's answer to an approval card on to the sidecar.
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

/// One-shot completion for the page's helper calls (greetings, follow-ups, summaries): no tools, no memory.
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
