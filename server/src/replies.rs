//! Live replies. The browser starts a reply with `POST /api/reply` and reads it back as an event
//! stream from `GET /api/reply?offset=N`. The server keeps the event log, so a browser that
//! disconnects (or reloads) catches up from where it stopped instead of restarting the reply.
//!
//! There is no model backend yet. `run_backend` is the one place a backend plugs in; until then
//! every reply ends with a "no backend configured" error.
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

/// Whether a model backend is wired in. The page reads this to say so up front.
pub const BACKEND_CONFIGURED: bool = false;

const NO_BACKEND: &str = "No backend is configured yet, so Jammy has nothing to answer with. Chat will work once a model backend is connected.";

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

/// Runs one reply against the model backend, appending its events to the reply's log.
async fn run_backend(_reply: &Reply, _request: Bytes, _started: Instant) -> Result<(), Failure> {
    Err(Failure { code: "no_backend", message: NO_BACKEND.into() })
}

#[post("/", data = "<data>")]
pub async fn start(
    id: ReplyId,
    data: Data<'_>,
    cfg: &State<Config>,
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
            result = timeout(Duration::from_secs(3600), run_backend(&reply, body, started)) => {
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
        Client::tracked(
            rocket::build()
                .manage(Config { page: "".into(), outputs: None })
                .manage(Replies::default())
                .mount("/api/reply", routes![start, read, stop]),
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
}
