use super::chats::{self, valid_id};
use super::store::Store;
use super::workspace::{is_keepalive, take_event_block, Workspace};
use super::jobs::{fail, JsonResponse};
use super::outputs::Outputs;
use super::request;
use super::routing;
use super::{valid_token, Config};
use rocket::data::{Data, ToByteUnit};
use rocket::http::hyper::body::Bytes;
use rocket::http::{Header, Status};
use rocket::request::{FromRequest, Outcome, Request};
use rocket::response::stream::ByteStream;
use rocket::tokio::{
    self,
    sync::{watch, Notify},
    time::{sleep, timeout},
};
use rocket::State;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const NO_BACKEND: &str = "No backend is configured, so Jammy has nothing to answer with. Set WORKSPACE_URL and WORKSPACE_TOKEN (see docs/docker.md).";

struct Failure {
    code: &'static str,
    message: String,
}

const MAX_REPLIES: usize = 32;
const RETENTION: Duration = Duration::from_secs(30 * 60);
const REPLY_TIME_LIMIT: Duration = Duration::from_secs(60 * 60);

/// How long a finished reply waits for the page to save it before the server writes it into the chat itself.
const SAVE_GRACE: Duration = Duration::from_secs(15);

#[derive(Clone, Default)]
pub struct Replies {
    entries: Arc<Mutex<HashMap<String, Arc<Reply>>>>,
    store: Option<Arc<Store>>,
    grace: Option<Duration>,
}

impl Replies {
    pub fn new(store: Option<Arc<Store>>) -> Self {
        Self { store, ..Self::default() }
    }

    /// Replies that write themselves into their chat `grace` after they finish (tests).
    #[cfg(test)]
    pub fn with_grace(store: Option<Arc<Store>>, grace: Duration) -> Self {
        Self { store, grace: Some(grace), ..Self::default() }
    }

    fn grace(&self) -> Duration {
        self.grace.unwrap_or(SAVE_GRACE)
    }

    /// How many replies (page, Discord or job runs) haven't finished yet. An app update waits for none.
    pub fn running(&self) -> usize {
        self.entries.lock().unwrap().values().filter(|reply| reply.log.borrow().finished.is_none()).count()
    }
}

#[derive(Default)]
pub struct Log {
    pub frames: Vec<Bytes>,
    pub finished: Option<Instant>,
}

struct Reply {
    log: watch::Sender<Log>,
    stop: Notify,
    waiting: Mutex<Waiting>,
}

/// The reply's open approval requests. Time spent waiting for an answer doesn't count towards the reply's time limit,
/// so a scheduled job can wait hours for someone to approve a command.
#[derive(Default)]
struct Waiting {
    open: Vec<String>,
    since: Option<Instant>,
    total: Duration,
}

impl Waiting {
    fn paused(&self) -> Duration {
        self.total + self.since.map_or(Duration::ZERO, |since| since.elapsed())
    }

    /// Follow an `approval` or `approval.resolved` event from the workspace.
    fn note(&mut self, event: &str, payload: &str) {
        let Some(id) = payload
            .strip_prefix("data: ")
            .and_then(|data| serde_json::from_str::<Value>(data).ok())
            .and_then(|data| data["id"].as_str().map(str::to_owned))
        else {
            return;
        };
        match event {
            "event: approval" if !self.open.contains(&id) => {
                self.open.push(id);
                self.since.get_or_insert_with(Instant::now);
            }
            "event: approval.resolved" => {
                self.open.retain(|open| *open != id);
                if self.open.is_empty() {
                    if let Some(since) = self.since.take() {
                        self.total += since.elapsed();
                    }
                }
            }
            _ => {}
        }
    }
}

fn frame(value: Value) -> Bytes {
    Bytes::from(format!("data: {value}\n\n"))
}

pub struct ReplyId(String);

#[rocket::async_trait]
impl<'r> FromRequest<'r> for ReplyId {
    type Error = ();

    async fn from_request(req: &'r Request<'_>) -> Outcome<Self, ()> {
        match req.headers().get_one("X-Jammy-Reply") {
            Some(id) if valid_token(id) => Outcome::Success(Self(id.to_owned())),
            _ => Outcome::Error((Status::BadRequest, ())),
        }
    }
}

fn emit(reply: &Reply, event: Value) {
    reply.log.send_modify(|log| log.frames.push(frame(event)));
}

async fn run_backend(
    workspace: Option<&Workspace>,
    reply: &Reply,
    request: Bytes,
    started: Instant,
) -> Result<(), Failure> {
    let Some(workspace) = workspace else {
        return Err(Failure { code: "no_backend", message: NO_BACKEND.into() });
    };
    let unreachable = |e: reqwest::Error| Failure {
        code: "workspace",
        message: format!("Jammy can't reach the workspace container: {e}"),
    };
    // The chat the reply belongs to, for details the privacy shield hides in this chat only.
    let chat = serde_json::from_slice::<Value>(&request).ok().and_then(|v| v["chat_id"].as_str().map(str::to_owned));
    let mut response = workspace.reply(request.to_vec()).await.map_err(unreachable)?;
    let status = response.status();
    emit(reply, json!({ "type": "start", "status": status.as_u16(), "sse": status.is_success() }));
    let data = |text: String| json!({ "type": "data", "text": text, "ms": started.elapsed().as_millis() as u64 });
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        emit(reply, data(body));
        return Ok(());
    }
    let mut buffer: Vec<u8> = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(unreachable)? {
        buffer.extend_from_slice(&chunk);
        while let Some(block) = take_event_block(&mut buffer) {
            if is_keepalive(&block) {
                continue;
            }
            let (event, payload) = block.split_once('\n').unwrap_or((&block, ""));
            match event {
                "event: done" => return Ok(()),
                "event: approval" | "event: approval.resolved" => {
                    reply.waiting.lock().unwrap().note(event, payload);
                    // A connection call that needs approval is only made with the user's answer to this card.
                    if event == "event: approval" {
                        workspace.secrets().note_card(payload);
                    }
                }
                // What the user decided on a privacy card: kept by the server, not shown in the chat.
                "event: privacy.learn" => {
                    workspace.privacy().learn(chat.as_deref(), payload.strip_prefix("data: ").unwrap_or(payload));
                    continue;
                }
                "event: error" => {
                    let message = payload
                        .strip_prefix("data: ")
                        .and_then(|data| serde_json::from_str::<Value>(data).ok())
                        .and_then(|data| data["message"].as_str().map(str::to_owned))
                        .unwrap_or_else(|| "The workspace returned an invalid error event.".into());
                    return Err(Failure { code: "workspace", message });
                }
                _ => {}
            }
            emit(reply, data(format!("{block}\n\n")));
        }
    }
    Err(Failure { code: "workspace", message: "The workspace ended the reply before it finished.".into() })
}

fn evict_oldest_finished(entries: &mut HashMap<String, Arc<Reply>>) -> Result<(), Status> {
    let oldest = entries
        .iter()
        .filter_map(|(key, reply)| reply.log.borrow().finished.map(|at| (at, key)))
        .min()
        .map(|(_, key)| key.clone())
        .ok_or(Status::TooManyRequests)?;
    entries.remove(&oldest);
    Ok(())
}

/// The page's request for a reply: which chat and message it answers, and how. The server builds the model request.
struct PageRequest {
    chat: String,
    message: String,
    model: Option<String>,
    /// `low`, `medium` or `high` when the person picked one; `None` is Auto.
    effort: Option<&'static str>,
}

fn page_request(body: &[u8]) -> Result<PageRequest, &'static str> {
    let request: Value = serde_json::from_slice(body).map_err(|_| "The request must be JSON.")?;
    let chat = request["chat_id"].as_str().filter(|id| valid_id(id)).ok_or("chat_id is missing or invalid.")?;
    let message = request["message_id"].as_str().filter(|id| valid_id(id)).ok_or("message_id is missing or invalid.")?;
    let model = request["model"].as_str().map(|m| m.chars().take(200).collect());
    // A page from before the effort picker replaced the thinking levels sends `level` (quick, deep or critical).
    let read = |key: &str| request[key].as_str().and_then(request::parse_effort);
    let effort = read("effort").or_else(|| read("level")).flatten();
    Ok(PageRequest { chat: chat.into(), message: message.into(), model, effort })
}

#[post("/", data = "<data>")]
pub async fn start(
    id: ReplyId,
    data: Data<'_>,
    cfg: &State<Config>,
    workspace: &State<Option<Arc<Workspace>>>,
    replies: &State<Replies>,
) -> Result<Status, JsonResponse> {
    let body = data.open(64.kibibytes()).into_bytes().await.map_err(|_| fail(Status::BadRequest, "Unreadable request."))?;
    if !body.is_complete() {
        return Err(fail(Status::PayloadTooLarge, "The request is too large."));
    }
    if replies.entries.lock().unwrap().contains_key(&id.0) {
        return Ok(Status::Accepted);
    }
    let PageRequest { chat: chat_id, message: message_id, model, effort } = page_request(&body).map_err(|e| fail(Status::BadRequest, e))?;
    let Some(store) = replies.store.clone() else {
        return Err(fail(Status::ServiceUnavailable, "This Jammy server has nowhere to keep chats, so it can't build a reply. Set JAMMY_DATA_DIR."));
    };
    let (chat, message) = (chat_id.clone(), message_id.clone());
    let built = tokio::task::spawn_blocking(move || request::build(&store.conn(), &chat, &message, model.as_deref(), effort))
        .await
        .map_err(|_| fail(Status::InternalServerError, "Building the request failed."))?
        .map_err(|e| fail(Status::Conflict, e))?;
    launch(replies, cfg.outputs.clone(), workspace.inner().clone(), id.0, built, Some((chat_id, message_id)))
        .map(|()| Status::Accepted)
        .map_err(|status| fail(status, "Too many replies are running at once."))
}

/// Start a reply with a built request body. `target` is the chat and message the server writes the reply into if
/// no page saves it. Starting a reply id that is already running does nothing.
pub fn launch(
    replies: &Replies,
    outputs: Option<Arc<Outputs>>,
    workspace: Option<Arc<Workspace>>,
    id: String,
    body: Value,
    target: Option<(String, String)>,
) -> Result<(), Status> {
    let reply = {
        let mut entries = replies.entries.lock().unwrap();
        if entries.contains_key(&id) {
            return Ok(());
        }
        if entries.len() == MAX_REPLIES {
            evict_oldest_finished(&mut entries)?;
        }
        let reply = Arc::new(Reply {
            log: watch::Sender::new(Log::default()),
            stop: Notify::new(),
            waiting: Mutex::default(),
        });
        entries.insert(id.clone(), reply.clone());
        reply
    };
    let replies = replies.clone();
    tokio::spawn(async move {
        let started = Instant::now();
        let mut body: Bytes = body.to_string().into_bytes().into();
        let mut output_id = None;
        if let Some((id, prepared)) = outputs.as_ref().and_then(|files| files.prepare(&body)) {
            output_id = Some(id);
            body = prepared.into();
        }
        let mut terminal = {
            let run = run_backend(workspace.as_deref(), &reply, body, started);
            tokio::pin!(run);
            loop {
                let limit = REPLY_TIME_LIMIT + reply.waiting.lock().unwrap().paused();
                tokio::select! {
                    biased;
                    _ = reply.stop.notified() => break json!({ "type": "stopped" }),
                    result = &mut run => break match result {
                        Ok(()) => json!({ "type": "done" }),
                        Err(failure) => json!({ "type": "error", "code": failure.code, "message": failure.message }),
                    },
                    // Time spent waiting for approvals may have grown meanwhile, so check the limit again before ending.
                    _ = sleep(limit.saturating_sub(started.elapsed())) => {
                        if started.elapsed() >= REPLY_TIME_LIMIT + reply.waiting.lock().unwrap().paused() {
                            break json!({ "type": "error", "code": "timeout", "message": "The reply reached Jammy's one-hour time limit." });
                        }
                    }
                }
            }
        };
        terminal["ms"] = json!(started.elapsed().as_millis() as u64);
        if terminal["type"] == "done" {
            if let (Some(outputs), Some(id)) = (outputs, output_id) {
                if let Ok(Some(manifest)) = tokio::task::spawn_blocking(move || outputs.manifest(&id)).await {
                    terminal["outputs"] = manifest;
                }
            }
        }
        reply.log.send_modify(|log| {
            log.frames.push(frame(terminal));
            log.finished = Some(Instant::now());
        });
        let mut waited = Duration::ZERO;
        if let (Some(store), Some((chat_id, _))) = (replies.store.clone(), target.as_ref()) {
            // Every routing decision and effort raise goes to the log at once, so it's easy to see how often chats move.
            let (frames, chat_id) = (reply.log.borrow().frames.clone(), chat_id.clone());
            let logged = tokio::task::spawn_blocking(move || routing::record(&store.conn(), &chat_id, &build_reply(&frames, 0).1)).await;
            if let Ok(Err(e)) = logged {
                eprintln!("jammy: can't log a routing decision: {e}");
            }
        }
        if let (Some(store), Some((chat_id, message_id))) = (replies.store.clone(), target) {
            waited = replies.grace();
            sleep(waited).await;
            let frames = reply.log.borrow().frames.clone();
            let reply_id = id.clone();
            let saved = tokio::task::spawn_blocking(move || {
                chats::finish_reply(&mut store.conn(), &chat_id, &message_id, &reply_id, |started| build_reply(&frames, started))
            })
            .await;
            if let Ok(Err(e)) = saved {
                eprintln!("jammy: can't save a finished reply: {e}");
            }
        }
        let completed = Arc::downgrade(&reply);
        drop(reply);
        sleep(RETENTION.saturating_sub(waited)).await;
        let mut entries = replies.entries.lock().unwrap();
        if entries
            .get(&id)
            .is_some_and(|entry| completed.as_ptr() == Arc::as_ptr(entry))
        {
            entries.remove(&id);
        }
    });
    Ok(())
}

impl Replies {
    /// The reply's log, to follow as it grows: each frame is one replay record (see docs/events.md).
    pub fn follow(&self, id: &str) -> Option<watch::Receiver<Log>> {
        self.entries.lock().unwrap().get(id).map(|reply| reply.log.subscribe())
    }

    /// Whether the reply is waiting for someone to answer an approval request.
    pub fn waiting(&self, id: &str) -> bool {
        self.entries.lock().unwrap().get(id).is_some_and(|reply| !reply.waiting.lock().unwrap().open.is_empty())
    }

    /// Ask a running reply to stop. False when there is no such reply.
    pub fn stop(&self, id: &str) -> bool {
        let entries = self.entries.lock().unwrap();
        let Some(reply) = entries.get(id) else { return false };
        reply.stop.notify_one();
        true
    }

    /// Pass an answer to one of the reply's approval requests (`{"id", "choice"}`) to the workspace. The page and the
    /// Discord bot both answer through here.
    pub async fn answer(&self, id: &str, body: Vec<u8>, workspace: Option<&Workspace>) -> Status {
        let finished = match self.entries.lock().unwrap().get(id) {
            Some(reply) => reply.log.borrow().finished.is_some(),
            None => return Status::NotFound,
        };
        if finished {
            return Status::Gone;
        }
        let Some(workspace) = workspace else {
            return Status::ServiceUnavailable;
        };
        // Noted before it is passed on: the workspace makes an approved connection call as soon as it has the answer.
        workspace.secrets().note_answer(&body);
        let status = match workspace.approval(body.clone()).await {
            Ok(response) if response.status().is_success() => Status::NoContent,
            Ok(response) if response.status() == reqwest::StatusCode::NOT_FOUND => Status::Gone,
            Ok(response) if response.status().is_client_error() => Status::BadRequest,
            _ => Status::BadGateway,
        };
        if status != Status::NoContent {
            workspace.secrets().forget(&body);
        }
        status
    }
}

#[post("/approval", data = "<data>")]
pub async fn approve(
    id: ReplyId,
    data: Data<'_>,
    workspace: &State<Option<Arc<Workspace>>>,
    replies: &State<Replies>,
) -> Status {
    if replies.follow(&id.0).is_none() {
        return Status::NotFound;
    }
    let Ok(body) = data.open(4.kibibytes()).into_bytes().await else {
        return Status::BadRequest;
    };
    if !body.is_complete() {
        return Status::PayloadTooLarge;
    }
    replies.answer(&id.0, body.into_inner(), workspace.inner().as_deref()).await
}

const STEP_MARK: &str = "\u{2063}";

pub fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

fn cut(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

/// Rebuild the assistant message the page would have saved from a reply's log, as `stream.js` (`replayReply`) and
/// `reply.js` (`run`) do. `started` is the message's start time in milliseconds; times in the log are offsets from it.
pub fn build_reply(frames: &[Bytes], started: i64) -> (String, Map<String, Value>) {
    #[derive(Default)]
    struct Built {
        content: String,
        reasoning: String,
        thinking: Option<(i64, i64)>,
        timings: Vec<(i64, Option<i64>)>,
        full: Map<String, Value>,
        out: Map<String, Value>,
        risk: Map<String, Value>,
        index: HashMap<String, usize>,
        early_risk: HashMap<String, Value>,
        shell_jobs: Vec<Value>,
        routed: Option<Value>,
        by: Option<Value>,
        raised: Vec<Value>,
        shield: Option<Value>,
    }
    let close = |timings: &mut Vec<(i64, Option<i64>)>, at: i64| timings.iter_mut().filter(|t| t.1.is_none()).for_each(|t| t.1 = Some(at));
    let mut b = Built::default();
    let mut meta = Map::new();
    let mut status = 0u64;
    let mut payload = String::new();
    let mut end = started;
    let ok = |status: u64| (200..300).contains(&status);
    for frame in frames {
        let Some(event) = std::str::from_utf8(frame)
            .ok()
            .and_then(|f| f.strip_prefix("data: "))
            .and_then(|f| serde_json::from_str::<Value>(f.trim_end()).ok())
        else {
            continue;
        };
        match event["type"].as_str().unwrap_or_default() {
            "start" => {
                status = event["status"].as_u64().unwrap_or(0);
                if ok(status) {
                    b = Built::default();
                }
            }
            "data" => {
                let now = started + event["ms"].as_i64().unwrap_or(0);
                end = now;
                let text = event["text"].as_str().unwrap_or_default();
                if !ok(status) {
                    payload.push_str(text);
                    continue;
                }
                let mut lines = text.lines();
                let name = lines.next().unwrap_or_default();
                let data: Value = lines.next().and_then(|d| d.strip_prefix("data: ")).and_then(|d| serde_json::from_str(d).ok()).unwrap_or(Value::Null);
                let text_of = |key: &str| data[key].as_str().unwrap_or_default().to_owned();
                match name {
                    "event: text" => {
                        close(&mut b.timings, now);
                        b.content.push_str(&text_of("delta"));
                    }
                    "event: reasoning" => {
                        b.reasoning.push_str(&text_of("delta"));
                        b.thinking = Some((b.thinking.map_or(now, |t| t.0), now));
                    }
                    "event: tool.start" => {
                        let (id, tool, emoji, label) = (text_of("id"), text_of("tool"), text_of("emoji"), text_of("label"));
                        let line = format!("{emoji} {tool}{}", if label.is_empty() { String::new() } else { format!(": {label}") });
                        let k = b.timings.len();
                        let details = json!({ "id": id, "tool": tool, "emoji": emoji, "label": label, "args": data["args"] });
                        b.full.insert(k.to_string(), json!(serde_json::to_string_pretty(&details).unwrap_or_default()));
                        if let Some(risk) = b.early_risk.remove(&id) {
                            b.risk.insert(k.to_string(), risk);
                        }
                        b.index.insert(id, k);
                        let step = line.split_whitespace().collect::<Vec<_>>().join(" ");
                        b.reasoning = format!("{}\n{STEP_MARK}{step}\n\n", b.reasoning.trim_end());
                        close(&mut b.timings, now);
                        b.timings.push((now, None));
                        b.content.push_str(&format!("\n`{line}`\n"));
                    }
                    "event: risk" => {
                        let level = text_of("level");
                        if !["low", "medium", "high"].contains(&level.as_str()) {
                            continue;
                        }
                        let source = text_of("source");
                        let source = if ["rules", "model", "error"].contains(&source.as_str()) { source } else { "model".into() };
                        let decision = text_of("decision");
                        let decision = if ["allowed", "blocked", "ask"].contains(&decision.as_str()) {
                            decision
                        } else if data["ask"] == true {
                            "ask".into()
                        } else {
                            "allowed".into()
                        };
                        let risk = json!({
                            "level": level, "reason": cut(&text_of("reason"), 300), "source": source, "ask": data["ask"] == true,
                            "decision": decision, "suggestion": cut(&text_of("suggestion"), 300),
                        });
                        match b.index.get(&text_of("id")) {
                            Some(k) => {
                                b.risk.insert(k.to_string(), risk);
                            }
                            None => {
                                b.early_risk.insert(text_of("id"), risk);
                            }
                        }
                    }
                    "event: route" => {
                        let model = text_of("model");
                        if !model.is_empty() {
                            let mut routed = json!({ "model": cut(&model, 200), "route": data["route"].as_str().map(|r| cut(r, 32)) });
                            if let Some(error) = data["error"].as_str() {
                                routed["error"] = json!(cut(error, 300));
                            }
                            if let Some(effort) = data["effort"].as_str().filter(|e| request::EFFORTS.contains(e)) {
                                routed["effort"] = json!(effort);
                            }
                            // How the router got here (first, up or stay), from which route, its reason, and on a
                            // stay what it made of the message.
                            if let Some(change) = data["change"].as_str().filter(|c| ["first", "up", "stay"].contains(c)) {
                                routed["change"] = json!(change);
                            }
                            for (key, max) in [("from", 32), ("said", 32), ("reason", 200)] {
                                if let Some(value) = data[key].as_str().filter(|v| !v.is_empty()) {
                                    routed[key] = json!(cut(value, max));
                                }
                            }
                            b.routed = Some(routed);
                        }
                    }
                    "event: privacy" => {
                        // What the privacy shield hid in the user's message (placeholder labels only, never the values).
                        let hidden: Vec<Value> = data["hidden"]
                            .as_array()
                            .map(|labels| labels.iter().filter_map(Value::as_str).take(20).map(|l| json!(cut(l, 48))).collect())
                            .unwrap_or_default();
                        let mut shield = json!({ "hidden": hidden });
                        if let Some(error) = data["error"].as_str() {
                            shield["error"] = json!(cut(error, 300));
                        }
                        b.shield = Some(shield);
                    }
                    "event: model" => {
                        // The model (and effort) that answered, shown as a label on the reply.
                        let model = text_of("model");
                        if !model.is_empty() {
                            let mut by = json!({ "model": cut(&model, 200) });
                            if let Some(effort) = data["effort"].as_str().filter(|e| request::EFFORTS.contains(e)) {
                                by["effort"] = json!(effort);
                            }
                            b.by = Some(by);
                        }
                    }
                    "event: effort" => {
                        // The agent raised its own reasoning effort; the chat keeps the higher one.
                        let (from, to) = (text_of("from"), text_of("to"));
                        if request::EFFORTS.contains(&to.as_str()) && b.raised.len() < 3 {
                            let from = if request::EFFORTS.contains(&from.as_str()) { json!(from) } else { Value::Null };
                            b.raised.push(json!({ "from": from, "to": to, "reason": cut(&text_of("reason"), 200) }));
                        }
                    }
                    "event: tool.end" => {
                        if let Some(k) = b.index.get(&text_of("id")) {
                            let result = json!({ "ok": data["ok"] != false, "text": text_of("output"), "cut": data["truncated"] == true });
                            b.out.insert(k.to_string(), result);
                        }
                        if let Some(job) = data["job_id"].as_str().filter(|id| valid_token(id)) {
                            b.shell_jobs.push(json!(job));
                        }
                    }
                    _ => {}
                }
            }
            kind => {
                let ms = event["ms"].as_i64().unwrap_or(end - started);
                end = started + ms;
                if kind == "stopped" {
                    meta.insert("stopped".into(), json!(true));
                } else if status != 0 && !ok(status) {
                    let error = format!("<b>The backend returned {status}.</b> {}", escape_html(&cut(&payload, 400)));
                    meta.insert("error".into(), json!(error));
                } else if kind == "error" {
                    let error = if event["code"] == "no_backend" {
                        "<b>No backend is configured.</b> Set <code>WORKSPACE_URL</code> and <code>WORKSPACE_TOKEN</code> in <code>.env</code> and restart Jammy.".to_owned()
                    } else {
                        format!("<b>Something went wrong.</b> {}", escape_html(event["message"].as_str().unwrap_or_default()))
                    };
                    meta.insert("error".into(), json!(error));
                } else if event["outputs"].is_object() {
                    meta.insert("outputs".into(), event["outputs"].clone());
                }
                break;
            }
        }
    }
    close(&mut b.timings, end);
    meta.insert("ms".into(), json!(end - started));
    meta.insert("tt".into(), json!(b.timings.iter().map(|(s, e)| json!({ "s": s, "e": e })).collect::<Vec<_>>()));
    if !b.reasoning.is_empty() {
        meta.insert("reasoning".into(), json!(b.reasoning));
    }
    if let Some((s, e)) = b.thinking {
        meta.insert("tk".into(), json!({ "s": s, "e": e }));
    }
    for (key, map) in [("full", b.full), ("out", b.out), ("risk", b.risk)] {
        if !map.is_empty() {
            meta.insert(key.into(), Value::Object(map));
        }
    }
    if !b.shell_jobs.is_empty() {
        meta.insert("shellJobs".into(), json!(b.shell_jobs));
    }
    if let Some(routed) = b.routed {
        meta.insert("routed".into(), routed);
    }
    if let Some(by) = b.by {
        meta.insert("by".into(), by);
    }
    if !b.raised.is_empty() {
        meta.insert("raised".into(), json!(b.raised));
    }
    if let Some(shield) = b.shield {
        meta.insert("shield".into(), shield);
    }
    (b.content, meta)
}

#[derive(Responder)]
#[response(content_type = "text/event-stream")]
pub struct Replay<T>(T, Header<'static>, Header<'static>);

#[get("/?<offset>")]
pub fn read(
    id: ReplyId,
    mut offset: usize,
    replies: &State<Replies>,
) -> Result<Replay<ByteStream![Bytes]>, Status> {
    let mut log = replies
        .entries
        .lock()
        .unwrap()
        .get(&id.0)
        .ok_or(Status::NotFound)?
        .log
        .subscribe();
    if offset > log.borrow().frames.len() {
        return Err(Status::RangeNotSatisfiable);
    }
    let stream = ByteStream! {
        loop {
            let (frame, finished) = {
                let state = log.borrow_and_update();
                (state.frames.get(offset).cloned(), state.finished.is_some())
            };
            if let Some(frame) = frame {
                offset += 1;
                yield frame;
            } else if finished {
                break;
            } else {
                match timeout(Duration::from_secs(10), log.changed()).await {
                    Ok(Ok(())) => {}
                    Ok(Err(_)) => break,
                    Err(_) => yield Bytes::from_static(b": keepalive\n\n"),
                }
            }
        }
    };
    Ok(Replay(
        stream,
        Header::new("Cache-Control", "no-cache, no-store, no-transform"),
        Header::new("X-Accel-Buffering", "no"),
    ))
}

#[delete("/")]
pub fn stop(id: ReplyId, replies: &State<Replies>) -> Status {
    if replies.stop(&id.0) {
        Status::NoContent
    } else {
        Status::NotFound
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rocket::local::asynchronous::Client;

    const ID: &str = "00000000000000000000000000000001";
    /// What the page sends: the chat and the assistant message the reply is for.
    const PAGE: &str = r#"{"chat_id":"c1","message_id":"m2"}"#;

    /// A store holding chat c1: "Hello" (m1) and the reply's message (m2).
    fn waiting_store() -> Arc<Store> {
        let store = Arc::new(Store::memory());
        let chat = json!({ "id": "c1", "title": "Hi", "messages": [
            { "id": "m1", "role": "user", "content": "Hello", "t": 1000 },
            { "id": "m2", "role": "assistant", "content": "", "t": 1000, "reply": ID, "tt": [] }
        ]});
        chats::put(&mut store.conn(), "c1", &chat, None).unwrap();
        store
    }

    async fn client() -> Client {
        client_with(None).await
    }

    async fn client_with(workspace: Option<Arc<Workspace>>) -> Client {
        Client::tracked(
            rocket::build()
                .manage(Config { page: "".into(), outputs: None, uploads: None })
                .manage(workspace)
                .manage(Replies::new(Some(waiting_store())))
                .mount("/api/reply", routes![start, read, stop, approve]),
        )
        .await
        .unwrap()
    }

    #[test]
    fn time_spent_waiting_for_approvals_is_not_counted_against_the_reply() {
        let mut waiting = Waiting::default();
        assert_eq!(waiting.paused(), Duration::ZERO);
        waiting.note("event: approval", r#"data: {"id":"a1"}"#);
        waiting.note("event: approval", r#"data: {"id":"a2"}"#);
        std::thread::sleep(Duration::from_millis(30));
        waiting.note("event: approval.resolved", r#"data: {"id":"a1"}"#);
        assert!(waiting.since.is_some(), "a2 is still open");
        waiting.note("event: approval.resolved", r#"data: {"id":"a2"}"#);
        let paused = waiting.paused();
        assert!(paused >= Duration::from_millis(30) && waiting.open.is_empty() && waiting.since.is_none());
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(waiting.paused(), paused, "nothing is open, so the clock runs again");
        waiting.note("event: approval", "data: not json");
        assert!(waiting.open.is_empty());
    }

    #[test]
    fn the_page_can_pick_a_model_and_an_effort() {
        let read = |body: &str| page_request(body.as_bytes()).unwrap();
        let picked = read(r#"{"chat_id":"c1","message_id":"m2","level":"deep","model":"kimi-k2","effort":"high"}"#);
        assert_eq!((picked.model.as_deref(), picked.effort), (Some("kimi-k2"), Some("high")));
        let auto = read(r#"{"chat_id":"c1","message_id":"m2","effort":"ultra"}"#);
        assert_eq!((auto.model, auto.effort), (None, None));
        // A page from before the effort picker sends a thinking level instead.
        assert_eq!(read(r#"{"chat_id":"c1","message_id":"m2","level":"critical"}"#).effort, Some("high"));
        assert_eq!(read(r#"{"chat_id":"c1","message_id":"m2","level":"quick","effort":"auto"}"#).effort, None);
    }

    fn id() -> Header<'static> {
        Header::new("X-Jammy-Reply", ID)
    }

    #[rocket::async_test]
    async fn a_reply_without_a_backend_ends_with_a_clear_error() {
        timeout(Duration::from_secs(5), async {
            let client = client().await;
            let body = PAGE;
            assert_eq!(client.post("/api/reply").header(id()).body(body).dispatch().await.status(), Status::Accepted);
            let log = client.get("/api/reply?offset=0").header(id()).dispatch().await.into_string().await.unwrap();
            assert!(log.contains(r#""type":"error""#));
            assert!(log.contains(r#""code":"no_backend""#));
            assert!(log.contains("No backend is configured"));
            assert!(!log.contains(r#""type":"done""#));
        })
        .await
        .unwrap();
    }

    #[rocket::async_test]
    async fn a_returning_reader_resumes_from_its_offset_without_restarting_the_reply() {
        timeout(Duration::from_secs(5), async {
            let client = client().await;
            for _ in 0..2 {
                assert_eq!(client.post("/api/reply").header(id()).body(PAGE).dispatch().await.status(), Status::Accepted);
            }
            let full = client.get("/api/reply?offset=0").header(id()).dispatch().await.into_string().await.unwrap();
            assert_eq!(full.matches("data: ").count(), 1, "starting twice must not run the reply twice");
            let tail = client.get("/api/reply?offset=1").header(id()).dispatch().await.into_string().await.unwrap();
            assert!(tail.is_empty());
            let beyond = client.get("/api/reply?offset=2").header(id()).dispatch().await;
            assert_eq!(beyond.status(), Status::RangeNotSatisfiable);
        })
        .await
        .unwrap();
    }

    #[rocket::async_test]
    async fn a_reply_for_a_chat_or_message_the_server_does_not_have_is_refused_with_why() {
        let client = client().await;
        let response = client.post("/api/reply").header(id()).body(r#"{"chat_id":"c1","message_id":"m9"}"#).dispatch().await;
        assert_eq!(response.status(), Status::Conflict);
        assert!(response.into_string().await.unwrap().contains("isn't saved on the server"));
        let response = client.post("/api/reply").header(id()).body(r#"{"messages":[]}"#).dispatch().await;
        assert_eq!(response.status(), Status::BadRequest);
        assert_eq!(client.get("/api/reply?offset=0").header(id()).dispatch().await.status(), Status::NotFound, "nothing was started");
    }

    #[rocket::async_test]
    async fn unknown_replies_and_bad_ids_are_refused() {
        let client = client().await;
        assert_eq!(client.get("/api/reply?offset=0").header(id()).dispatch().await.status(), Status::NotFound);
        assert_eq!(client.delete("/api/reply").header(id()).dispatch().await.status(), Status::NotFound);
        let bad = Header::new("X-Jammy-Reply", "not-a-token");
        assert_eq!(client.get("/api/reply?offset=0").header(bad).dispatch().await.status(), Status::BadRequest);
    }

    async fn mock_workspace(response: &'static str) -> (Arc<Workspace>, tokio::task::JoinHandle<String>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let seen = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                let n = socket.read(&mut buf).await.unwrap();
                request.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&request).into_owned();
                if let Some((head, body)) = text.split_once("\r\n\r\n") {
                    let length = head
                        .lines()
                        .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length: ").and_then(|v| v.parse::<usize>().ok()))
                        .unwrap_or(0);
                    if body.len() >= length {
                        break;
                    }
                }
            }
            socket.write_all(response.as_bytes()).await.unwrap();
            socket.shutdown().await.unwrap();
            String::from_utf8_lossy(&request).into_owned()
        });
        (Arc::new(Workspace::new(&url, "s3cret")), seen)
    }

    #[rocket::async_test]
    async fn a_reply_relays_the_sidecars_events_and_finishes() {
        timeout(Duration::from_secs(5), async {
            let (workspace, seen) = mock_workspace(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n\
                 event: tool.start\ndata: {\"id\":\"call_1\",\"tool\":\"shell\",\"label\":\"ls\"}\n\n: keepalive\n\n\
                 event: tool.end\ndata: {\"id\":\"call_1\",\"ok\":true,\"output\":\"hello.txt\",\"truncated\":false}\n\n\
                 event: text\ndata: {\"delta\":\"Hi 🍓\"}\n\nevent: done\ndata: {}\n\n",
            )
            .await;
            let client = client_with(Some(workspace)).await;
            let body = PAGE;
            assert_eq!(client.post("/api/reply").header(id()).body(body).dispatch().await.status(), Status::Accepted);
            let log = client.get("/api/reply?offset=0").header(id()).dispatch().await.into_string().await.unwrap();
            assert!(log.contains(r#""type":"start""#) && log.contains(r#""sse":true"#));
            assert!(log.contains("event: tool.start") && log.contains("event: tool.end"));
            assert!(log.contains("hello.txt"));
            assert!(log.contains("Hi 🍓"));
            assert!(!log.contains("keepalive"));
            assert!(log.contains(r#""type":"done""#));
            let request = seen.await.unwrap();
            assert!(request.starts_with("POST /reply"));
            assert!(request.to_ascii_lowercase().contains("authorization: bearer s3cret"));
            let sent: Value = serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap();
            assert_eq!(sent["messages"][1], json!({ "role": "user", "content": "Hello" }));
            assert!(!sent["messages"][0]["content"].as_str().unwrap().contains("Effort:"));
            assert_eq!((sent["chat_id"].clone(), sent["reasoning_effort"].clone(), sent["stream"].clone()), (json!("c1"), json!("medium"), json!(true)));
        })
        .await
        .unwrap();
    }

    #[rocket::async_test]
    async fn a_launched_reply_can_be_followed_stopped_and_keeps_its_own_fields() {
        timeout(Duration::from_secs(5), async {
            let done = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\nevent: done\ndata: {}\n\n";
            let (workspace, seen) = mock_workspace(done).await;
            let replies = Replies::default();
            let body = json!({ "channel": "discord", "messages": [{ "role": "user", "content": "Hello" }] });
            launch(&replies, None, Some(workspace), ID.into(), body, None).unwrap();
            let mut log = replies.follow(ID).unwrap();
            while log.borrow_and_update().finished.is_none() {
                log.changed().await.unwrap();
            }
            assert!(seen.await.unwrap().contains(r#""channel":"discord""#));
            assert!(replies.stop(ID));
            assert!(!replies.stop("00000000000000000000000000000002"));
        })
        .await
        .unwrap();
    }

    #[rocket::async_test]
    async fn an_interrupted_stream_and_a_provider_error_both_end_in_a_failed_reply() {
        timeout(Duration::from_secs(5), async {
            let (workspace, _) = mock_workspace("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\nevent: text\ndata: {\"delta\":\"No event: done here\"}\n\n").await;
            let client = client_with(Some(workspace)).await;
            client.post("/api/reply").header(id()).body(PAGE).dispatch().await;
            let log = client.get("/api/reply?offset=0").header(id()).dispatch().await.into_string().await.unwrap();
            assert!(log.contains("ended the reply before it finished"));
            assert!(!log.contains(r#""type":"done""#));

            let (workspace, _) = mock_workspace(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\nevent: error\ndata: {\"message\":\"The model provider returned 429: slow down\"}\n\n",
            )
            .await;
            let client = client_with(Some(workspace)).await;
            client.post("/api/reply").header(id()).body(PAGE).dispatch().await;
            let log = client.get("/api/reply?offset=0").header(id()).dispatch().await.into_string().await.unwrap();
            assert!(log.contains("429: slow down"));
            assert!(log.contains(r#""type":"error""#));
            assert!(!log.contains(r#""type":"done""#));
        })
        .await
        .unwrap();
    }

    #[rocket::async_test]
    async fn a_rejected_or_unreachable_workspace_ends_the_reply_with_what_happened() {
        timeout(Duration::from_secs(5), async {
            let (workspace, _) = mock_workspace("HTTP/1.1 401 Unauthorized\r\nContent-Length: 12\r\nConnection: close\r\n\r\nunauthorised").await;
            let client = client_with(Some(workspace)).await;
            client.post("/api/reply").header(id()).body(PAGE).dispatch().await;
            let log = client.get("/api/reply?offset=0").header(id()).dispatch().await.into_string().await.unwrap();
            assert!(log.contains(r#""status":401"#) && log.contains(r#""sse":false"#) && log.contains("unauthorised"));

            let client = client_with(Some(Arc::new(Workspace::new("http://127.0.0.1:1", "x")))).await;
            client.post("/api/reply").header(id()).body(PAGE).dispatch().await;
            let log = client.get("/api/reply?offset=0").header(id()).dispatch().await.into_string().await.unwrap();
            assert!(log.contains("can't reach the workspace container"));
        })
        .await
        .unwrap();
    }

    #[rocket::async_test]
    async fn an_approval_answer_reaches_the_sidecar_and_a_stale_one_is_gone() {
        timeout(Duration::from_secs(5), async {
            let (workspace, _) = mock_workspace("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\nevent: done\ndata: {}\n\n").await;
            let client = client_with(Some(workspace)).await;
            let answer = r#"{"id":"abc","choice":"once"}"#;
            assert_eq!(client.post("/api/reply/approval").header(id()).body(answer).dispatch().await.status(), Status::NotFound);
            client.post("/api/reply").header(id()).body(PAGE).dispatch().await;
            client.get("/api/reply?offset=0").header(id()).dispatch().await.into_string().await.unwrap();
            assert_eq!(client.post("/api/reply/approval").header(id()).body(answer).dispatch().await.status(), Status::Gone);
        })
        .await
        .unwrap();

        timeout(Duration::from_secs(5), async {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let workspace = Arc::new(Workspace::new(&format!("http://{}", listener.local_addr().unwrap()), "s3cret"));
            let sidecar = tokio::spawn(async move {
                let mut held = Vec::new();
                let mut seen = Vec::new();
                for _ in 0..3 {
                    let (mut socket, _) = listener.accept().await.unwrap();
                    let mut buf = [0u8; 4096];
                    let n = socket.read(&mut buf).await.unwrap();
                    let request = String::from_utf8_lossy(&buf[..n]).into_owned();
                    if request.starts_with("POST /reply") {
                        held.push(socket);
                        continue;
                    }
                    let status = if seen.is_empty() { "204 No Content" } else { "404 Not Found" };
                    seen.push(request);
                    socket.write_all(format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
                }
                seen
            });
            let client = client_with(Some(workspace)).await;
            client.post("/api/reply").header(id()).body(PAGE).dispatch().await;
            sleep(Duration::from_millis(200)).await;
            let answer = r#"{"id":"abc","choice":"once"}"#;
            assert_eq!(client.post("/api/reply/approval").header(id()).body(answer).dispatch().await.status(), Status::NoContent);
            assert_eq!(client.post("/api/reply/approval").header(id()).body(answer).dispatch().await.status(), Status::Gone);
            let seen = sidecar.await.unwrap();
            assert!(seen[0].starts_with("POST /approval"));
            assert!(seen[0].to_ascii_lowercase().contains("authorization: bearer s3cret"));
            assert!(seen[0].ends_with(answer));
        })
        .await
        .unwrap();
    }

    #[rocket::async_test]
    async fn the_saved_shell_risk_choice_is_added_to_the_request_and_the_pages_own_is_dropped() {
        timeout(Duration::from_secs(5), async {
            let (workspace, seen) = mock_workspace("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\nevent: done\ndata: {}\n\n").await;
            let safety = crate::safety::Safety::new(Some(Arc::new(crate::store::Store::memory())));
            safety.set(Some("off")).unwrap();
            let workspace = Arc::new(Arc::try_unwrap(workspace).ok().unwrap().with_safety(safety));
            let client = client_with(Some(workspace)).await;
            client.post("/api/reply").header(id()).body(r#"{"chat_id":"c1","message_id":"m2","shell_risk":"approval"}"#).dispatch().await;
            client.get("/api/reply?offset=0").header(id()).dispatch().await.into_string().await.unwrap();
            let request = seen.await.unwrap();
            assert!(request.contains(r#""shell_risk":"off""#) && !request.contains(r#""shell_risk":"approval""#), "{request}");
        })
        .await
        .unwrap();
    }

    #[rocket::async_test]
    async fn a_reply_that_nobody_saved_is_written_into_its_chat_by_the_server() {
        timeout(Duration::from_secs(5), async {
            let (workspace, _) = mock_workspace(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n\
                 event: reasoning\ndata: {\"delta\":\"Look first.\"}\n\n\
                 event: risk\ndata: {\"id\":\"call_1\",\"level\":\"low\",\"reason\":\"read only\",\"source\":\"rules\"}\n\n\
                 event: tool.start\ndata: {\"id\":\"call_1\",\"tool\":\"shell\",\"emoji\":\"💻\",\"label\":\"ls\",\"args\":{\"command\":\"ls\"}}\n\n\
                 event: tool.end\ndata: {\"id\":\"call_1\",\"ok\":true,\"output\":\"hello.txt\",\"truncated\":false}\n\n\
                 event: text\ndata: {\"delta\":\"One file.\"}\n\nevent: done\ndata: {}\n\n",
            )
            .await;
            let store = Arc::new(Store::memory());
            let waiting = json!({ "id": "c1", "title": "Files", "messages": [
                { "id": "m1", "role": "user", "content": "What's here?", "t": 1000 },
                { "id": "m2", "role": "assistant", "content": "", "t": 1000, "reply": ID, "tt": [] }
            ]});
            chats::put(&mut store.conn(), "c1", &waiting, None).unwrap();
            let replies = Replies { store: Some(store.clone()), grace: Some(Duration::from_millis(50)), ..Replies::default() };
            let client = Client::tracked(
                rocket::build()
                    .manage(Config { page: "".into(), outputs: None, uploads: None })
                    .manage(Some(workspace))
                    .manage(replies)
                    .mount("/api/reply", routes![start, read, stop, approve]),
            )
            .await
            .unwrap();
            let body = r#"{"chat_id":"c1","message_id":"m2"}"#;
            client.post("/api/reply").header(id()).body(body).dispatch().await;
            client.get("/api/reply?offset=0").header(id()).dispatch().await.into_string().await.unwrap();
            let message = loop {
                sleep(Duration::from_millis(20)).await;
                let chat = chats::load(&store.conn(), "c1").unwrap().unwrap();
                if chat["messages"][1].get("reply").is_none() {
                    break chat["messages"][1].clone();
                }
            };
            assert_eq!(message["content"], "\n`💻 shell: ls`\nOne file.");
            assert!(message["reasoning"].as_str().unwrap().starts_with("Look first.\n\u{2063}💻 shell: ls"));
            assert_eq!(message["out"]["0"]["text"], "hello.txt");
            assert_eq!(message["risk"]["0"]["level"], "low");
            assert_eq!(message["risk"]["0"]["decision"], "allowed", "an older workspace's event without a decision");
            assert!(message["full"]["0"].as_str().unwrap().contains("\"command\": \"ls\""));
            assert_eq!(message["tt"].as_array().unwrap().len(), 1);
            assert!(message.get("error").is_none());
        })
        .await
        .unwrap();
    }

    #[test]
    fn a_failed_reply_is_rebuilt_with_an_escaped_error() {
        let frames = [
            frame(json!({ "type": "start", "status": 200, "sse": true })),
            frame(json!({ "type": "data", "text": "event: text\ndata: {\"delta\":\"Partial\"}\n\n", "ms": 5 })),
            frame(json!({ "type": "error", "code": "workspace", "message": "429 <slow down>", "ms": 9 })),
        ];
        let (content, meta) = build_reply(&frames, 100);
        assert_eq!(content, "Partial");
        assert_eq!(meta["error"], "<b>Something went wrong.</b> 429 &lt;slow down&gt;");
        assert_eq!(meta["ms"], 9);
        let frames = [
            frame(json!({ "type": "start", "status": 401, "sse": false })),
            frame(json!({ "type": "data", "text": "<unauthorised>", "ms": 5 })),
            frame(json!({ "type": "done", "ms": 6 })),
        ];
        assert_eq!(build_reply(&frames, 0).1["error"], "<b>The backend returned 401.</b> &lt;unauthorised&gt;");
        let outputs = json!({ "id": "0123456789abcdef0123456789abcdef", "files": [{ "name": "chart.png", "size": 10 }] });
        let done = [frame(json!({ "type": "start", "status": 200, "sse": true })), frame(json!({ "type": "done", "ms": 4, "outputs": outputs }))];
        assert_eq!(build_reply(&done, 0).1["outputs"], outputs, "generated files are kept with the message");
        let stopped = [frame(json!({ "type": "stopped", "ms": 3 }))];
        assert_eq!(build_reply(&stopped, 0).1["stopped"], true);
    }

    #[test]
    fn the_routers_pick_is_kept_with_the_reply() {
        let routed = |route: &str| {
            let frames = [
                frame(json!({ "type": "start", "status": 200, "sse": true })),
                frame(json!({ "type": "data", "text": format!("event: route\ndata: {route}\n\n"), "ms": 2 })),
                frame(json!({ "type": "data", "text": "event: text\ndata: {\"delta\":\"Hi\"}\n\n", "ms": 5 })),
                frame(json!({ "type": "done", "ms": 6 })),
            ];
            build_reply(&frames, 0).1.get("routed").cloned()
        };
        assert_eq!(routed(r#"{"route":"private","model":"opencode-go/glm-5.3"}"#), Some(json!({ "model": "opencode-go/glm-5.3", "route": "private" })));
        assert_eq!(
            routed(r#"{"route":null,"model":"glm-5","error":"the router failed"}"#),
            Some(json!({ "model": "glm-5", "route": null, "error": "the router failed" }))
        );
        assert_eq!(routed(r#"{"route":"general"}"#), None, "a route without a model is left out");
        assert_eq!(
            routed(r#"{"route":"private","model":"glm","change":"up","from":"general","reason":"medical records","said":"","junk":1}"#),
            Some(json!({ "model": "glm", "route": "private", "change": "up", "from": "general", "reason": "medical records" }))
        );
        assert_eq!(routed(r#"{"route":"code","model":"k","change":"sideways"}"#), Some(json!({ "model": "k", "route": "code" })));
    }

    #[test]
    fn the_agents_effort_raises_are_kept_with_the_reply() {
        let frames = [
            frame(json!({ "type": "start", "status": 200, "ms": 0 })),
            frame(json!({ "type": "data", "text": "event: effort\ndata: {\"from\":\"low\",\"to\":\"high\",\"reason\":\"a subtle bug\"}\n\n", "ms": 2 })),
            frame(json!({ "type": "data", "text": "event: effort\ndata: {\"from\":\"high\",\"to\":\"ultra\"}\n\n", "ms": 3 })),
            frame(json!({ "type": "done", "ms": 4 })),
        ];
        assert_eq!(build_reply(&frames, 0).1["raised"], json!([{ "from": "low", "to": "high", "reason": "a subtle bug" }]));
    }

    #[test]
    fn what_the_privacy_shield_hid_is_kept_with_the_reply_by_label() {
        let frames = [frame(json!({ "type": "start", "status": 200, "sse": true })), frame(json!({
            "type": "data", "text": "event: privacy\ndata: {\"hidden\":[\"EMAIL_A\",3],\"error\":\"detector down\"}\n\n", "ms": 1,
        }))];
        assert_eq!(build_reply(&frames, 0).1.get("shield"), Some(&json!({ "hidden": ["EMAIL_A"], "error": "detector down" })));
    }

    #[test]
    fn the_model_that_answered_is_kept_with_the_reply() {
        let by = |data: &str| {
            let frames = [
                frame(json!({ "type": "start", "status": 200, "sse": true })),
                frame(json!({ "type": "data", "text": format!("event: model\ndata: {data}\n\n"), "ms": 1 })),
                frame(json!({ "type": "data", "text": "event: text\ndata: {\"delta\":\"Hi\"}\n\n", "ms": 2 })),
                frame(json!({ "type": "done", "ms": 3 })),
            ];
            build_reply(&frames, 0).1.get("by").cloned()
        };
        assert_eq!(by(r#"{"model":"opencode-go/glm-5.3","effort":"high"}"#), Some(json!({ "model": "opencode-go/glm-5.3", "effort": "high" })));
        assert_eq!(by(r#"{"model":"glm-5","effort":"ultra"}"#), Some(json!({ "model": "glm-5" })), "an unknown effort is left out");
        assert_eq!(by(r#"{"effort":"low"}"#), None, "no model, no label");
    }

    #[rocket::async_test]
    async fn stopping_a_reply_closes_the_connection_to_the_sidecar() {
        use tokio::io::AsyncReadExt;
        timeout(Duration::from_secs(5), async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let workspace = Arc::new(Workspace::new(&format!("http://{}", listener.local_addr().unwrap()), "x"));
            let closed = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                let _ = socket.read(&mut buf).await.unwrap();
                while socket.read(&mut buf).await.unwrap_or(0) > 0 {}
            });
            let client = client_with(Some(workspace)).await;
            client.post("/api/reply").header(id()).body(PAGE).dispatch().await;
            sleep(Duration::from_millis(200)).await;
            assert_eq!(client.delete("/api/reply").header(id()).dispatch().await.status(), Status::NoContent);
            closed.await.unwrap();
            let log = client.get("/api/reply?offset=0").header(id()).dispatch().await.into_string().await.unwrap();
            assert!(log.contains(r#""type":"stopped""#));
        })
        .await
        .unwrap();
    }
}
