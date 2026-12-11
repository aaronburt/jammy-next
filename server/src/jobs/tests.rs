use super::*;
use rocket::http::{ContentType, Header};
use rocket::local::asynchronous::Client;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::timeout;

const DONE: &str = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n\
    event: text\ndata: {\"delta\":\"Backups \"}\n\n: keepalive\n\n\
    event: tool.start\ndata: {\"id\":\"c1\",\"tool\":\"shell\",\"emoji\":\"💻\",\"label\":\"ls /backups\",\"args\":{}}\n\n\
    event: tool.end\ndata: {\"id\":\"c1\",\"ok\":true,\"output\":\"a\",\"truncated\":false}\n\n\
    event: text\ndata: {\"delta\":\"are fine.\"}\n\nevent: done\ndata: {}\n\n";

async fn mock(response: &'static str, hold: bool) -> (Arc<Workspace>, Arc<Mutex<Vec<String>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let log = log.clone();
            tokio::spawn(async move {
                let mut request = Vec::new();
                let mut buf = [0u8; 4096];
                loop {
                    let n = socket.read(&mut buf).await.unwrap_or(0);
                    request.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&request).into_owned();
                    if n == 0 {
                        return;
                    }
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
                log.lock().unwrap().push(String::from_utf8_lossy(&request).into_owned());
                if hold {
                    while socket.read(&mut buf).await.unwrap_or(0) > 0 {}
                    return;
                }
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    (Arc::new(Workspace::new(&url, "s3cret")), seen)
}

fn jobs_with(workspace: Option<Arc<Workspace>>) -> Arc<Jobs> {
    jobs_on(Store::memory(), workspace, Tz::UTC)
}

fn jobs_on(store: Store, workspace: Option<Arc<Workspace>>, zone: Tz) -> Arc<Jobs> {
    let store = Arc::new(store);
    Jobs::new(store.clone(), workspace, None, Replies::with_grace(Some(store), Duration::from_millis(20)), zone)
}

fn job_body() -> Value {
    json!({ "name": "Backups", "schedule": "0 9 * * 1-5", "prompt": "Check the backups." })
}

async fn finished(jobs: &Jobs, id: &str) {
    timeout(Duration::from_secs(5), async {
        while jobs.is_running(id) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the run should have ended");
    // The run's reply writes itself into the job's chat a moment after it ends, when no page saved it.
    tokio::time::sleep(Duration::from_millis(100)).await;
}

fn runs_of(jobs: &Jobs, id: &str) -> Vec<(String, String, String)> {
    let conn = jobs.store.conn();
    let mut statement = conn.prepare("SELECT status, content, COALESCE(error, '') FROM runs WHERE job_id = ?1 ORDER BY started").unwrap();
    let rows = statement.query_map([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(Result::unwrap).collect();
    rows
}

fn local(zone: &str, y: i32, mo: u32, d: u32, h: u32, mi: u32) -> i64 {
    zone.parse::<Tz>().unwrap().with_ymd_and_hms(y, mo, d, h, mi, 0).unwrap().timestamp()
}

#[test]
fn a_daily_job_keeps_its_local_time_across_daylight_saving() {
    let zone = "America/New_York";
    let mut at = local(zone, 2026, 3, 6, 12, 0);
    for day in [7, 8, 9] {
        at = next_after("0 9 * * *", zone, at).unwrap();
        assert_eq!(at, local(zone, 2026, 3, day, 9, 0), "9:00 on March {day}");
    }
    assert_eq!(local(zone, 2026, 3, 8, 9, 0) - local(zone, 2026, 3, 7, 9, 0), 23 * 3600);
    let mut at = local(zone, 2026, 10, 30, 12, 0);
    at = next_after("0 9 * * *", zone, at).unwrap();
    assert_eq!(at, local(zone, 2026, 10, 31, 9, 0));
    for day in [1, 2] {
        at = next_after("0 9 * * *", zone, at).unwrap();
        assert_eq!(at, local(zone, 2026, 11, day, 9, 0));
    }
    assert_eq!(local(zone, 2026, 11, 1, 9, 0) - local(zone, 2026, 10, 31, 9, 0), 25 * 3600);
}

#[test]
fn a_time_skipped_by_the_clocks_runs_when_they_move_and_a_repeated_time_runs_once() {
    let zone = "America/New_York";
    let first = next_after("30 2 * * *", zone, local(zone, 2026, 3, 7, 12, 0)).unwrap();
    assert_eq!(first, local(zone, 2026, 3, 8, 3, 0));
    assert_eq!(next_after("30 2 * * *", zone, first).unwrap(), local(zone, 2026, 3, 9, 2, 30));
    let first = next_after("30 1 * * *", zone, local(zone, 2026, 10, 31, 12, 0)).unwrap();
    assert_eq!(next_after("30 1 * * *", zone, first).unwrap(), local(zone, 2026, 11, 2, 1, 30));
}

#[test]
fn bad_schedules_zones_and_settings_are_refused_with_a_reason() {
    let jobs = jobs_with(None);
    let refused = |patch: Value| {
        let mut body = job_body();
        body.as_object_mut().unwrap().extend(patch.as_object().unwrap().clone());
        jobs.create(&body).err().expect("should be refused")
    };
    assert!(refused(json!({ "schedule": "every day" })).contains("five fields"));
    assert!(refused(json!({ "schedule": "* * * * * *" })).contains("five fields"));
    assert!(refused(json!({ "schedule": "61 * * * *" })).contains("valid schedule"));
    assert!(refused(json!({ "schedule": "0 9 31 2 *" })).contains("never comes up"));
    assert!(refused(json!({ "timezone": "Mars/Base" })).contains("time zone"));
    assert!(refused(json!({ "effort": "max" })).contains("effort"));
    assert!(refused(json!({ "level": "max" })).contains("level"));
    assert!(refused(json!({ "prompt": "  " })).contains("prompt is required"));
    assert!(refused(json!({ "name": "two\nlines" })).contains("single line"));
    assert!(refused(json!({ "once": "yes" })).contains("true or false"));
    assert!(jobs.all().unwrap().is_empty());
    assert!(jobs.create(&json!({ "name": "A", "schedule": "@daily", "prompt": "p" })).is_ok());
}

#[test]
fn a_job_is_created_in_the_servers_zone_and_editing_keeps_what_isnt_changed() {
    let jobs = jobs_on(Store::memory(), None, "Europe/London".parse().unwrap());
    let job = jobs.create(&job_body()).unwrap();
    assert_eq!((job.timezone.as_str(), job.effort, job.enabled), ("Europe/London", None, true));
    assert!(job.next_run.unwrap() > now());
    let paused = jobs.update(&job, &json!({ "enabled": false })).unwrap();
    assert_eq!((paused.name.as_str(), paused.prompt.as_str(), paused.next_run), ("Backups", "Check the backups.", None));
    let resumed = jobs.update(&paused, &json!({ "enabled": true, "schedule": "*/5 * * * *", "timezone": "Asia/Tokyo" })).unwrap();
    assert_eq!((resumed.schedule.as_str(), resumed.timezone.as_str()), ("*/5 * * * *", "Asia/Tokyo"));
    assert!(resumed.next_run.unwrap() <= now() + 300);
    assert_eq!(jobs.update(&resumed, &json!({ "effort": "high" })).unwrap().effort, Some("high"));
}

#[test]
fn jobs_saved_or_sent_with_a_thinking_level_get_the_matching_effort() {
    let store = Store::memory();
    store.conn().execute("INSERT INTO jobs (id, name, schedule, timezone, prompt, level, created) VALUES ('old','n','@daily','UTC','p','critical',1)", []).unwrap();
    let jobs = jobs_on(store, None, "UTC".parse().unwrap());
    let old = jobs.get("old").unwrap().unwrap();
    assert_eq!(old.effort, Some("high"));
    assert_eq!(jobs.view(&old)["effort"], "high");
    let mut body = job_body();
    body["level"] = json!("quick");
    assert_eq!(jobs.create(&body).unwrap().effort, Some("low"));
}

#[rocket::async_test]
async fn a_run_collects_the_reply_and_sends_the_job_as_an_unattended_request() {
    let (workspace, seen) = mock(DONE, false).await;
    let jobs = jobs_with(Some(workspace));
    let job = jobs.create(&json!({ "name": "Backups", "schedule": "0 9 * * *", "prompt": "Check the backups.", "effort": "medium" })).unwrap();
    let id = job.id.clone();
    jobs.start(job).unwrap();
    finished(&jobs, &id).await;

    let runs = runs_of(&jobs, &id);
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].0, "ok");
    assert_eq!(runs[0].1, "Backups \n`💻 shell: ls /backups`\nare fine.");
    let job = jobs.get(&id).unwrap().unwrap();
    assert_eq!(job.last_status.as_deref(), Some("ok"));
    assert!(job.last_run.is_some());

    let request = seen.lock().unwrap()[0].clone();
    assert!(request.starts_with("POST /reply"));
    assert!(request.to_ascii_lowercase().contains("authorization: bearer s3cret"));
    let body: Value = serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(body["job"], true);
    assert_eq!(body["reasoning_effort"], "medium");
    assert_eq!(body["chat_id"], job.last_run_id.unwrap());
    assert_eq!(body["messages"][1], json!({ "role": "user", "content": "Check the backups." }));
    let system = body["messages"][0]["content"].as_str().unwrap();
    assert!(system.contains("unattended") && system.contains("Effort: medium."));
}

#[rocket::async_test]
async fn each_run_is_added_to_the_jobs_chat_in_history_and_the_next_run_sees_it() {
    let (workspace, seen) = mock(DONE, false).await;
    let jobs = jobs_with(Some(workspace));
    let job = jobs.create(&job_body()).unwrap();
    let id = job.id.clone();
    for _ in 0..2 {
        jobs.start(jobs.get(&id).unwrap().unwrap()).unwrap();
        finished(&jobs, &id).await;
    }
    let job = jobs.get(&id).unwrap().unwrap();
    let chat_id = job.chat_id.clone().expect("the job has a chat");
    let chat = chats::load(&jobs.store.conn(), &chat_id).unwrap().unwrap();
    assert_eq!(chat["title"], "Backups");
    assert_eq!(chat["source"], "scheduled");
    assert_eq!(chat["unreadReply"], true);
    let messages = chat["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 4, "one chat for the job, two messages per run");
    assert_eq!(messages[2]["role"], "user");
    assert_eq!(messages[2]["content"], "Check the backups.");
    assert_eq!(messages[3]["content"], "Backups \n`💻 shell: ls /backups`\nare fine.");
    let run_chat: String = jobs.store.conn().query_row("SELECT chat_id FROM runs WHERE id = ?1", [job.last_run_id.unwrap()], |r| r.get(0)).unwrap();
    assert_eq!(run_chat, chat_id);
    let second = seen.lock().unwrap()[1].clone();
    let body: Value = serde_json::from_str(second.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(
        body["messages"].as_array().unwrap()[1..],
        [
            json!({ "role": "user", "content": "Check the backups." }),
            json!({ "role": "assistant", "content": "Backups \n\nare fine." }),
            json!({ "role": "user", "content": "Check the backups." }),
        ]
    );
}

#[rocket::async_test]
async fn a_provider_error_fails_the_run_and_keeps_what_came_before() {
    let (workspace, _) = mock(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n\
         event: text\ndata: {\"delta\":\"Starting. \"}\n\nevent: error\ndata: {\"message\":\"The model provider returned 429: slow down\"}\n\n",
        false,
    )
    .await;
    let jobs = jobs_with(Some(workspace));
    let job = jobs.create(&job_body()).unwrap();
    let id = job.id.clone();
    jobs.start(job).unwrap();
    finished(&jobs, &id).await;
    assert_eq!(runs_of(&jobs, &id), vec![("error".into(), "Starting. ".into(), "The model provider returned 429: slow down".into())]);
    assert_eq!(jobs.get(&id).unwrap().unwrap().last_status.as_deref(), Some("error"));

    let unreachable = jobs_with(Some(Arc::new(Workspace::new("http://127.0.0.1:1", "x"))));
    let job = unreachable.create(&job_body()).unwrap();
    let id = job.id.clone();
    unreachable.start(job).unwrap();
    finished(&unreachable, &id).await;
    assert!(runs_of(&unreachable, &id)[0].2.contains("can't reach the workspace container"));
}

#[rocket::async_test]
async fn two_runs_of_one_job_never_overlap_and_stopping_ends_the_run() {
    let (workspace, seen) = mock(DONE, true).await;
    let jobs = jobs_with(Some(workspace));
    let job = jobs.create(&job_body()).unwrap();
    let id = job.id.clone();
    jobs.start(job).unwrap();
    assert_eq!(jobs.start(jobs.get(&id).unwrap().unwrap()), Err(Refused::Busy));
    assert!(!jobs.stop("unknown"));
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(seen.lock().unwrap().len(), 1, "the second start must not reach the workspace");
    assert!(jobs.stop(&id));
    finished(&jobs, &id).await;
    assert_eq!(runs_of(&jobs, &id)[0].0, "stopped");
    assert_eq!(jobs.get(&id).unwrap().unwrap().last_status.as_deref(), Some("stopped"));
    assert!(jobs.start(jobs.get(&id).unwrap().unwrap()).is_ok());
    jobs.stop(&id);
}

#[rocket::async_test]
async fn a_job_that_came_due_while_the_server_was_down_runs_once_on_start() {
    let (workspace, seen) = mock(DONE, false).await;
    let jobs = jobs_with(Some(workspace));
    let job = jobs.create(&json!({ "name": "Often", "schedule": "* * * * *", "prompt": "p" })).unwrap();
    let id = job.id.clone();
    let at = now() / 60 * 60 + 5;
    jobs.store.conn().execute("UPDATE jobs SET next_run = ?2 WHERE id = ?1", params![id, at - 3 * 86400]).unwrap();

    jobs.tick(at);
    finished(&jobs, &id).await;
    jobs.tick(at + 1);
    jobs.tick(at + 2);
    tokio::time::sleep(Duration::from_millis(100)).await;
    finished(&jobs, &id).await;

    assert_eq!(runs_of(&jobs, &id).len(), 1, "three days of missed minutes make one run");
    assert_eq!(seen.lock().unwrap().len(), 1);
    let next = jobs.get(&id).unwrap().unwrap().next_run.unwrap();
    assert_eq!(next, at + 55);
}

#[rocket::async_test]
async fn a_slot_that_comes_due_during_a_run_is_skipped_and_a_one_off_job_turns_itself_off() {
    let (workspace, seen) = mock(DONE, true).await;
    let jobs = jobs_with(Some(workspace));
    let job = jobs.create(&json!({ "name": "Often", "schedule": "* * * * *", "prompt": "p" })).unwrap();
    let id = job.id.clone();
    jobs.start(job).unwrap();
    jobs.tick(now() + 120);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(seen.lock().unwrap().len(), 1);
    assert!(jobs.get(&id).unwrap().unwrap().next_run.unwrap() > now() + 120, "the skipped slot moves on");
    jobs.stop(&id);
    finished(&jobs, &id).await;

    let (workspace, _) = mock(DONE, false).await;
    let jobs = jobs_with(Some(workspace));
    let once = jobs.create(&json!({ "name": "Once", "schedule": "* * * * *", "prompt": "p", "once": true })).unwrap();
    let id = once.id.clone();
    jobs.tick(now() + 120);
    finished(&jobs, &id).await;
    let after = jobs.get(&id).unwrap().unwrap();
    assert_eq!((after.enabled, after.next_run), (false, None));
    jobs.tick(now() + 600);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(runs_of(&jobs, &id).len(), 1);
}

#[rocket::async_test]
async fn without_a_backend_nothing_runs_and_due_jobs_wait() {
    let jobs = jobs_with(None);
    let job = jobs.create(&job_body()).unwrap();
    let due = job.next_run.unwrap();
    assert_eq!(jobs.start(jobs.get(&job.id).unwrap().unwrap()), Err(Refused::NoBackend));
    jobs.tick(due + 1);
    assert_eq!(jobs.get(&job.id).unwrap().unwrap().next_run, Some(due));
    assert!(runs_of(&jobs, &job.id).is_empty());
}

#[test]
fn a_run_cut_off_by_a_restart_is_marked_failed_and_old_runs_are_pruned() {
    let store = Store::memory();
    {
        let conn = store.conn();
        conn.execute("INSERT INTO jobs (id, name, schedule, timezone, prompt, level, created, last_status, last_run_id) VALUES ('j','n','* * * * *','UTC','p','quick',1,'running','r')", []).unwrap();
        conn.execute("INSERT INTO runs (id, job_id, started, status) VALUES ('r','j',1,'running')", []).unwrap();
    }
    let jobs = jobs_on(store, None, Tz::UTC);
    assert_eq!(runs_of(&jobs, "j"), vec![("error".into(), "".into(), "Jammy restarted during this run.".into())]);
    assert_eq!(jobs.get("j").unwrap().unwrap().last_status.as_deref(), Some("error"));
}

#[test]
fn a_run_cut_off_by_a_restart_says_so_in_the_jobs_chat_instead_of_waiting_forever() {
    let store = Store::memory();
    {
        let mut conn = store.conn();
        conn.execute("INSERT INTO jobs (id, name, schedule, timezone, prompt, level, created, last_status, last_run_id) VALUES ('j','n','* * * * *','UTC','p','quick',1,'running','r')", []).unwrap();
        conn.execute("INSERT INTO runs (id, job_id, started, status) VALUES ('r','j',1,'running')", []).unwrap();
        add_run(&mut conn, "j", "n", "p", "r", 1).unwrap();
    }
    let jobs = jobs_on(store, None, Tz::UTC);
    let chat_id = jobs.get("j").unwrap().unwrap().chat_id.unwrap();
    let chat = chats::load(&jobs.store.conn(), &chat_id).unwrap().unwrap();
    let answer = &chat["messages"][1];
    assert_eq!(answer["id"], "r");
    assert!(answer.get("reply").is_none(), "the page must not try to follow a reply that is gone");
    assert!(answer["error"].as_str().unwrap().contains("Jammy restarted during this run."));
}

/// A workspace whose run asks for approval of a risky command, then carries on once `/approval` is answered.
async fn approving_workspace() -> (Arc<Workspace>, Arc<Mutex<Vec<String>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let answered = Arc::new(tokio::sync::Notify::new());
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let (log, answered) = (log.clone(), answered.clone());
            tokio::spawn(async move {
                let mut request = Vec::new();
                let mut buf = [0u8; 4096];
                loop {
                    let n = socket.read(&mut buf).await.unwrap_or(0);
                    request.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&request).into_owned();
                    if n == 0 {
                        return;
                    }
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
                let text = String::from_utf8_lossy(&request).into_owned();
                log.lock().unwrap().push(text.clone());
                if text.starts_with("POST /approval") {
                    answered.notify_one();
                    let _ = socket.write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n").await;
                    return;
                }
                let _ = socket
                    .write_all(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n\
                         event: tool.start\ndata: {\"id\":\"c1\",\"tool\":\"shell\",\"emoji\":\"💻\",\"label\":\"rm -rf /backups/old\",\"args\":{}}\n\n\
                         event: approval\ndata: {\"id\":\"a1\",\"call\":\"c1\",\"tool\":\"shell\",\"args\":{\"command\":\"rm -rf /backups/old\"},\"level\":\"high\",\"reason\":\"deletes recursively\",\"unattended\":true}\n\n"
                            .as_bytes(),
                    )
                    .await;
                answered.notified().await;
                let _ = socket
                    .write_all(
                        "event: approval.resolved\ndata: {\"id\":\"a1\",\"choice\":\"approved\"}\n\n\
                         event: tool.end\ndata: {\"id\":\"c1\",\"ok\":true,\"output\":\"\",\"truncated\":false}\n\n\
                         event: text\ndata: {\"delta\":\"Cleared the old backups.\"}\n\nevent: done\ndata: {}\n\n"
                            .as_bytes(),
                    )
                    .await;
                let _ = socket.shutdown().await;
            });
        }
    });
    (Arc::new(Workspace::new(&url, "s3cret")), seen)
}

#[rocket::async_test]
async fn a_risky_command_in_a_job_waits_in_its_chat_until_someone_approves_it() {
    let (workspace, seen) = approving_workspace().await;
    let jobs = jobs_with(Some(workspace.clone()));
    let job = jobs.create(&job_body()).unwrap();
    let id = job.id.clone();
    let run = jobs.start(job).unwrap();

    // The run waits: the jobs tab says so, and the job's chat holds a live reply the page follows and answers.
    timeout(Duration::from_secs(5), async {
        while !jobs.view(&jobs.get(&id).unwrap().unwrap())["waiting"].as_bool().unwrap() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the run should wait for approval");
    let job = jobs.get(&id).unwrap().unwrap();
    let chat = chats::load(&jobs.store.conn(), job.chat_id.as_deref().unwrap()).unwrap().unwrap();
    assert_eq!(chat["messages"][0]["content"], "Check the backups.");
    assert_eq!((chat["messages"][1]["id"].as_str(), chat["messages"][1]["reply"].as_str()), (Some(run.as_str()), Some(run.as_str())));
    let log = jobs.replies.follow(&run).unwrap();
    assert!(log.borrow().frames.iter().any(|f| String::from_utf8_lossy(f).contains("event: approval")));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(jobs.is_running(&id), "nobody answered yet, so the run keeps waiting");

    // Approving later, as the page's card does, lets the run finish.
    let status = jobs.replies.answer(&run, br#"{"id":"a1","choice":"once"}"#.to_vec(), Some(&workspace)).await;
    assert_eq!(status, Status::NoContent);
    finished(&jobs, &id).await;
    assert_eq!(runs_of(&jobs, &id)[0].0, "ok");
    assert!(!jobs.view(&jobs.get(&id).unwrap().unwrap())["waiting"].as_bool().unwrap());
    let approval = seen.lock().unwrap().iter().find(|r| r.starts_with("POST /approval")).cloned().unwrap();
    assert!(approval.ends_with(r#"{"id":"a1","choice":"once"}"#));
    let chat = chats::load(&jobs.store.conn(), job.chat_id.as_deref().unwrap()).unwrap().unwrap();
    let answer = &chat["messages"][1];
    assert!(answer.get("reply").is_none());
    assert_eq!(answer["content"], "\n`💻 shell: rm -rf /backups/old`\nCleared the old backups.");
}

#[rocket::async_test]
async fn the_page_and_the_agent_use_the_same_api_but_the_agent_needs_the_token() {
    let (workspace, _) = mock(DONE, false).await;
    let jobs = jobs_with(Some(workspace.clone()));
    let client = Client::tracked(
        rocket::build()
            .manage(Some(workspace))
            .manage(Some(jobs.clone()))
            .mount("/api/jobs", crate::job_routes())
            .mount("/internal/jobs", crate::job_routes()),
    )
    .await
    .unwrap();
    let token = Header::new("Authorization", "Bearer s3cret");

    assert_eq!(client.get("/internal/jobs").dispatch().await.status(), Status::Unauthorized);
    assert_eq!(client.get("/internal/jobs").header(Header::new("Authorization", "Bearer nope")).dispatch().await.status(), Status::Unauthorized);
    assert_eq!(client.get("/api/jobs").dispatch().await.status(), Status::Ok);

    let created = client.post("/internal/jobs").header(token.clone()).header(ContentType::JSON).body(job_body().to_string()).dispatch().await;
    assert_eq!(created.status(), Status::Created);
    let created: Value = serde_json::from_str(&created.into_string().await.unwrap()).unwrap();
    let id = created["id"].as_str().unwrap().to_owned();
    assert_eq!((created["timezone"].as_str(), created["enabled"].as_bool()), (Some("UTC"), Some(true)));
    let listed: Value = serde_json::from_str(&client.get("/api/jobs").dispatch().await.into_string().await.unwrap()).unwrap();
    assert_eq!(listed["timezone"], "UTC");
    assert_eq!(listed["jobs"][0]["name"], "Backups");

    let bad = client.post("/api/jobs").header(ContentType::JSON).body(r#"{"name":"x","schedule":"nope","prompt":"p"}"#).dispatch().await;
    assert_eq!(bad.status(), Status::BadRequest);
    assert!(bad.into_string().await.unwrap().contains("five fields"));
    assert_eq!(client.post("/api/jobs").header(ContentType::JSON).body("not json").dispatch().await.status(), Status::BadRequest);

    let patched = client.patch(format!("/api/jobs/{id}")).header(ContentType::JSON).body(r#"{"enabled":false}"#).dispatch().await;
    assert_eq!(patched.status(), Status::Ok);
    assert_eq!(client.post(format!("/api/jobs/{id}/stop")).dispatch().await.status(), Status::Conflict);

    assert_eq!(client.post(format!("/api/jobs/{id}/run")).dispatch().await.status(), Status::Accepted);
    finished(&jobs, &id).await;
    let list: Value = serde_json::from_str(&client.get(format!("/api/jobs/{id}/runs")).dispatch().await.into_string().await.unwrap()).unwrap();
    let run = list["runs"][0]["id"].as_str().unwrap().to_owned();
    assert_eq!(list["runs"][0]["status"], "ok");
    assert!(list["runs"][0].get("content").is_none());
    let detail: Value = serde_json::from_str(&client.get(format!("/api/jobs/{id}/runs/{run}")).dispatch().await.into_string().await.unwrap()).unwrap();
    assert_eq!(detail["content"], "Backups \n`💻 shell: ls /backups`\nare fine.");
    assert_eq!(detail["job"]["prompt"], "Check the backups.");

    assert_eq!(client.get(format!("/api/jobs/{}/runs", "0".repeat(32))).dispatch().await.status(), Status::NotFound);
    assert_eq!(client.delete("/internal/jobs/".to_owned() + &id).header(token).dispatch().await.status(), Status::NoContent);
    assert_eq!(client.get(format!("/api/jobs/{id}/runs")).dispatch().await.status(), Status::NotFound);
}

#[rocket::async_test]
async fn without_a_database_the_api_says_jobs_are_off() {
    let client = Client::tracked(rocket::build().manage(None::<Arc<Workspace>>).manage(None::<Arc<Jobs>>).mount("/api/jobs", crate::job_routes()))
        .await
        .unwrap();
    let response = client.get("/api/jobs").dispatch().await;
    assert_eq!(response.status(), Status::ServiceUnavailable);
    assert!(response.into_string().await.unwrap().contains("JAMMY_DATA_DIR"));
}
