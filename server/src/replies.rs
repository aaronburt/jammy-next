//! Live replies. The browser starts a reply with `POST /api/reply` and reads it back as an event
//! stream from `GET /api/reply?offset=N`. The server keeps the event log, so a browser that
//! disconnects (or reloads) catches up from where it stopped instead of restarting the reply.
//!
//! The model backend is the workspace sidecar (see workspace.rs): `run_backend` streams its server-sent events into the
//! reply's log unchanged, and the page parses them. Without `WORKSPACE_URL` every reply ends with a "no backend" error.
use super::workspace::Workspace;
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
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const NO_BACKEND: &str = "No backend is configured, so Jammy has nothing to answer with. Set WORKSPACE_URL and WORKSPACE_TOKEN (see docs/docker.md).";

/// Why a reply failed. `code` lets the page tell the failures it has a message of its own for.
struct Failure {
    code: &'static str,
    message: String,
}

const MAX_REPLIES: usize = 32;
const RETENTION: Duration = Duration::from_secs(30 * 60);

#[derive(Clone, Default)]
pub struct Replies(Arc<Mutex<HashMap<String, Arc<Reply>>>>);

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

/// Runs one reply against the workspace sidecar, appending its events to the reply's log. The sidecar's stream is the
/// page's format already, so it is relayed whole event by event; only keepalive comments are dropped.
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
        while let Some(end) = buffer.windows(2).position(|w| w == b"\n\n") {
            let block = String::from_utf8_lossy(&buffer[..end]).into_owned();
            buffer.drain(..end + 2);
            if block.lines().all(|line| line.starts_with(':')) {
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
        let mut entries = replies.0.lock().unwrap();
        if entries.contains_key(&id.0) {
            return Ok(Status::Accepted);
        }
        if entries.len() == MAX_REPLIES {
            let oldest = entries
                .iter()
                .filter_map(|(key, reply)| reply.log.borrow().finished.map(|at| (at, key)))
                .min()
                .map(|(_, key)| key.clone())
                .ok_or(Status::TooManyRequests)?;
            entries.remove(&oldest);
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
            result = timeout(Duration::from_secs(3600), run_backend(workspace.as_deref(), &reply, body, started)) => {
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
        let completed = Arc::downgrade(&reply);
        drop(reply);
        sleep(RETENTION).await;
        let mut entries = replies.0.lock().unwrap();
        if entries
            .get(&id.0)
            .is_some_and(|entry| completed.as_ptr() == Arc::as_ptr(entry))
        {
            entries.remove(&id.0);
        }
    });
    Ok(Status::Accepted)
}

/// The user's answer to an approval card in a live reply: `{"id": ..., "choice": "once" | "deny"}`. The sidecar is
/// waiting inside the reply's run, so its answer resumes that run. 410 means the request was already answered or expired.
#[post("/approval", data = "<data>")]
pub async fn approve(
    id: ReplyId,
    data: Data<'_>,
    workspace: &State<Option<Arc<Workspace>>>,
    replies: &State<Replies>,
) -> Status {
    let finished = match replies.0.lock().unwrap().get(&id.0) {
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
        .0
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
    let entries = replies.0.lock().unwrap();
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

    /// A stand-in for the sidecar: answers one request with `response` and reports what it was sent.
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
            // A sidecar that keeps the reply open, first accepting an answer and then reporting it already answered.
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
                        held.push(socket); // never answered: the reply stays open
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
    async fn stopping_a_reply_closes_the_connection_to_the_sidecar() {
        use tokio::io::AsyncReadExt;
        timeout(Duration::from_secs(5), async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let workspace = Arc::new(Workspace::new(&format!("http://{}", listener.local_addr().unwrap()), "x"));
            let closed = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                let _ = socket.read(&mut buf).await.unwrap();
                // Never answers; resolves when jammy hangs up.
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
