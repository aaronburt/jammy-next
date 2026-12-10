use super::chats::{self, valid_id};
use super::store::Store;
use super::workspace::{is_keepalive, take_event_block, Workspace};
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

    fn grace(&self) -> Duration {
        self.grace.unwrap_or(SAVE_GRACE)
    }
}

#[derive(Default)]
struct Log {
    frames: Vec<Bytes>,
    finished: Option<Instant>,
}

struct Reply {
    log: watch::Sender<Log>,
    stop: Notify,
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

#[post("/", data = "<data>")]
pub async fn start(
    id: ReplyId,
    data: Data<'_>,
    cfg: &State<Config>,
    workspace: &State<Option<Arc<Workspace>>>,
    replies: &State<Replies>,
) -> Result<Status, Status> {
    let body = data
        .open(20.mebibytes())
        .into_bytes()
        .await
        .map_err(|_| Status::BadRequest)?;
    if !body.is_complete() {
        return Err(Status::PayloadTooLarge);
    }
    let reply = {
        let mut entries = replies.entries.lock().unwrap();
        if entries.contains_key(&id.0) {
            return Ok(Status::Accepted);
        }
        if entries.len() == MAX_REPLIES {
            evict_oldest_finished(&mut entries)?;
        }
        let reply = Arc::new(Reply {
            log: watch::Sender::new(Log::default()),
            stop: Notify::new(),
        });
        entries.insert(id.0.clone(), reply.clone());
        reply
    };
    let outputs = cfg.outputs.clone();
    let replies = replies.inner().clone();
    let target = serde_json::from_slice::<Value>(&body).ok().and_then(|request| {
        let chat = request["chat_id"].as_str().filter(|id| valid_id(id))?.to_owned();
        let message = request["message_id"].as_str().filter(|id| valid_id(id))?.to_owned();
        Some((chat, message))
    });
    let workspace = workspace.inner().clone();
    tokio::spawn(async move {
        let started = Instant::now();
        let mut body: Bytes = body.into_inner().into();
        let mut output_id = None;
        if let Some((id, prepared)) = outputs.as_ref().and_then(|files| files.prepare(&body)) {
            output_id = Some(id);
            body = prepared.into();
        }
        let mut terminal = tokio::select! {
            biased;
            _ = reply.stop.notified() => json!({ "type": "stopped" }),
            result = timeout(REPLY_TIME_LIMIT, run_backend(workspace.as_deref(), &reply, body, started)) => {
                match result {
                    Ok(Ok(())) => json!({ "type": "done" }),
                    Ok(Err(failure)) => json!({ "type": "error", "code": failure.code, "message": failure.message }),
                    Err(_) => json!({ "type": "error", "code": "timeout", "message": "The reply reached Jammy's one-hour time limit." }),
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
        if let (Some(store), Some((chat_id, message_id))) = (replies.store.clone(), target) {
            waited = replies.grace();
            sleep(waited).await;
            let frames = reply.log.borrow().frames.clone();
            let reply_id = id.0.clone();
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
            .get(&id.0)
            .is_some_and(|entry| completed.as_ptr() == Arc::as_ptr(entry))
        {
            entries.remove(&id.0);
        }
    });
    Ok(Status::Accepted)
}

#[post("/approval", data = "<data>")]
pub async fn approve(
    id: ReplyId,
    data: Data<'_>,
    workspace: &State<Option<Arc<Workspace>>>,
    replies: &State<Replies>,
) -> Status {
    let finished = match replies.entries.lock().unwrap().get(&id.0) {
        Some(reply) => reply.log.borrow().finished.is_some(),
        None => return Status::NotFound,
    };
    if finished {
        return Status::Gone;
    }
    let Some(workspace) = workspace.inner() else {
        return Status::ServiceUnavailable;
    };
    let Ok(body) = data.open(4.kibibytes()).into_bytes().await else {
        return Status::BadRequest;
    };
    if !body.is_complete() {
        return Status::PayloadTooLarge;
    }
    match workspace.approval(body.into_inner()).await {
        Ok(response) if response.status().is_success() => Status::NoContent,
        Ok(response) if response.status() == reqwest::StatusCode::NOT_FOUND => Status::Gone,
        Ok(response) if response.status().is_client_error() => Status::BadRequest,
        _ => Status::BadGateway,
    }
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
                        let risk = json!({ "level": level, "reason": cut(&text_of("reason"), 300), "source": source, "ask": data["ask"] == true });
                        match b.index.get(&text_of("id")) {
                            Some(k) => {
                                b.risk.insert(k.to_string(), risk);
                            }
                            None => {
                                b.early_risk.insert(text_of("id"), risk);
                            }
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
    let entries = replies.entries.lock().unwrap();
    let Some(reply) = entries.get(&id.0) else {
        return Status::NotFound;
    };
    reply.stop.notify_one();
    Status::NoContent
}

#[cfg(test)]
mod tests {
    use super::*;
    use rocket::local::asynchronous::Client;

    const ID: &str = "00000000000000000000000000000001";

    async fn client() -> Client {
        client_with(None).await
    }

    async fn client_with(workspace: Option<Arc<Workspace>>) -> Client {
        Client::tracked(
            rocket::build()
                .manage(Config { page: "".into(), outputs: None, uploads: None })
                .manage(workspace)
                .manage(Replies::default())
                .mount("/api/reply", routes![start, read, stop, approve]),
        )
        .await
        .unwrap()
    }

    fn id() -> Header<'static> {
        Header::new("X-Jammy-Reply", ID)
    }

    #[rocket::async_test]
    async fn a_reply_without_a_backend_ends_with_a_clear_error() {
        timeout(Duration::from_secs(5), async {
            let client = client().await;
            let body = r#"{"messages":[{"role":"user","content":"Hello"}]}"#;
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
                assert_eq!(client.post("/api/reply").header(id()).body("{}").dispatch().await.status(), Status::Accepted);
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
            let body = r#"{"messages":[{"role":"user","content":"Hello"}]}"#;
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
            assert!(request.ends_with(body));
        })
        .await
        .unwrap();
    }

    #[rocket::async_test]
    async fn an_interrupted_stream_and_a_provider_error_both_end_in_a_failed_reply() {
        timeout(Duration::from_secs(5), async {
            let (workspace, _) = mock_workspace("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\nevent: text\ndata: {\"delta\":\"No event: done here\"}\n\n").await;
            let client = client_with(Some(workspace)).await;
            client.post("/api/reply").header(id()).body("{}").dispatch().await;
            let log = client.get("/api/reply?offset=0").header(id()).dispatch().await.into_string().await.unwrap();
            assert!(log.contains("ended the reply before it finished"));
            assert!(!log.contains(r#""type":"done""#));

            let (workspace, _) = mock_workspace(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\nevent: error\ndata: {\"message\":\"The model provider returned 429: slow down\"}\n\n",
            )
            .await;
            let client = client_with(Some(workspace)).await;
            client.post("/api/reply").header(id()).body("{}").dispatch().await;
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
            client.post("/api/reply").header(id()).body("{}").dispatch().await;
            let log = client.get("/api/reply?offset=0").header(id()).dispatch().await.into_string().await.unwrap();
            assert!(log.contains(r#""status":401"#) && log.contains(r#""sse":false"#) && log.contains("unauthorised"));

            let client = client_with(Some(Arc::new(Workspace::new("http://127.0.0.1:1", "x")))).await;
            client.post("/api/reply").header(id()).body("{}").dispatch().await;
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
            client.post("/api/reply").header(id()).body("{}").dispatch().await;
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
            client.post("/api/reply").header(id()).body("{}").dispatch().await;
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
            client.post("/api/reply").header(id()).body(r#"{"messages":[],"shell_risk":"auto"}"#).dispatch().await;
            client.get("/api/reply?offset=0").header(id()).dispatch().await.into_string().await.unwrap();
            let request = seen.await.unwrap();
            assert!(request.contains(r#""shell_risk":"off""#) && !request.contains(r#""shell_risk":"auto""#), "{request}");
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
            let body = r#"{"chat_id":"c1","message_id":"m2","messages":[{"role":"user","content":"What's here?"}]}"#;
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
            client.post("/api/reply").header(id()).body("{}").dispatch().await;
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
