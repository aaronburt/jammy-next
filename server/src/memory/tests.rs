use super::*;

const MIN: i64 = 60_000;
const IDLE: i64 = 30 * MIN;

fn chat(conn: &Connection, id: &str, source: &str, updated: i64, messages: &[(&str, &str, Value)]) {
    conn.execute(
        "INSERT INTO chats (id, title, created, updated, source, rev) VALUES (?1, ?2, 0, ?3, ?4, 1)
         ON CONFLICT(id) DO UPDATE SET updated = ?3",
        params![id, format!("Chat {id}"), updated, source],
    )
    .unwrap();
    conn.execute("DELETE FROM messages WHERE chat_id = ?1", [id]).unwrap();
    for (seq, (role, content, meta)) in messages.iter().enumerate() {
        conn.execute(
            "INSERT INTO messages (chat_id, seq, id, role, content, meta, created) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0)",
            params![id, seq as i64, format!("m{seq}"), role, content, meta.to_string()],
        )
        .unwrap();
    }
}

fn none() -> Value {
    json!({})
}

#[test]
fn only_quiet_recent_page_chats_are_read_with_their_new_messages() {
    let store = Store::memory();
    let conn = store.conn();
    let now = 100 * 24 * 60 * MIN;
    let talk = [("user", "I live in Leeds", none()), ("assistant", "🐚 shell: ls\nNoted, Leeds.", none())];
    chat(&conn, "busy", "jammy", now - 5 * MIN, &talk);
    chat(&conn, "discord", "discord", now - 2 * IDLE, &talk);
    chat(&conn, "job", "scheduled", now - 2 * IDLE, &talk);
    chat(&conn, "ancient", "jammy", now - 8 * 24 * 60 * MIN, &talk);
    assert!(next_pending(&conn, now, IDLE).unwrap().is_none());

    chat(&conn, "quiet", "jammy", now - 2 * IDLE, &talk);
    let pending = next_pending(&conn, now, IDLE).unwrap().unwrap();
    assert_eq!((pending.chat_id.as_str(), pending.count), ("quiet", 2));
    let body = pending.body.clone().unwrap();
    assert_eq!(body["title"], "Chat quiet");
    assert_eq!(body["private"], false);
    assert_eq!(body["messages"], json!([{ "role": "user", "text": "I live in Leeds" }, { "role": "assistant", "text": "Noted, Leeds." }]));

    let answer = json!({ "saved": [{ "name": "user-profile", "updated": false }], "note": "saved user-profile", "model": "hy4" });
    record(&conn, &pending, &Outcome::Done(answer), now).unwrap();
    assert!(next_pending(&conn, now, IDLE).unwrap().is_none(), "read once");
    let listed = recent(&conn).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!((listed[0]["title"].as_str(), listed[0]["saved"][0]["name"].as_str()), (Some("Chat quiet"), Some("user-profile")));

    // Renamed but nothing new said: marked as seen without a model call.
    chat(&conn, "quiet", "jammy", now - IDLE - MIN, &talk);
    let pending = next_pending(&conn, now, IDLE).unwrap().unwrap();
    assert!(pending.body.is_none());
    record(&conn, &pending, &Outcome::Skipped, now).unwrap();
    assert!(next_pending(&conn, now, IDLE).unwrap().is_none());
    assert_eq!(recent(&conn).unwrap()[0]["saved"][0]["name"], "user-profile", "a skip doesn't hide the last save");

    // New messages later: only they are sent, with the last two before them for context. A private route is passed on.
    let mut more = talk.to_vec();
    more.push(("user", "My dog is called Rex", none()));
    more.push(("assistant", "Lovely name.", json!({ "routed": { "route": "private", "model": "glm" } })));
    chat(&conn, "quiet", "jammy", now - IDLE - 1, &more);
    let body = next_pending(&conn, now, IDLE).unwrap().unwrap().body.unwrap();
    assert_eq!(body["private"], true);
    let texts: Vec<(bool, &str)> = body["messages"].as_array().unwrap().iter().map(|m| (m["earlier"] == true, m["text"].as_str().unwrap())).collect();
    assert_eq!(texts, [(true, "I live in Leeds"), (true, "Noted, Leeds."), (false, "My dog is called Rex"), (false, "Lovely name.")]);
}

#[test]
fn a_failed_read_waits_for_the_chat_to_change_and_then_reads_everything_again() {
    let store = Store::memory();
    let conn = store.conn();
    let now = 100 * 24 * 60 * MIN;
    let talk = [("user", "I use Arch, by the way", none())];
    chat(&conn, "c", "jammy", now - IDLE, &talk);
    let pending = next_pending(&conn, now, IDLE).unwrap().unwrap();
    record(&conn, &pending, &Outcome::Failed("The model provider returned 429: slow down".into(), Some("hy4".into())), now).unwrap();
    assert!(next_pending(&conn, now + 60 * MIN, IDLE).unwrap().is_none(), "no retry");
    let shown = &recent(&conn).unwrap()[0];
    assert_eq!((shown["error"].as_str(), shown["model"].as_str()), (Some("The model provider returned 429: slow down"), Some("hy4")));

    chat(&conn, "c", "jammy", now + MIN, &[talk[0].clone(), ("user", "and Neovim", none())]);
    let body = next_pending(&conn, now + 60 * MIN, IDLE).unwrap().unwrap().body.unwrap();
    assert_eq!(body["messages"].as_array().unwrap().len(), 2, "the unread first message is sent again");
}

#[test]
fn deleting_a_chat_forgets_how_far_it_was_read() {
    let store = Store::memory();
    let conn = store.conn();
    chat(&conn, "c", "jammy", 0, &[("user", "hi", none())]);
    let pending = Pending { chat_id: "c".into(), updated: 0, count: 1, body: None };
    record(&conn, &pending, &Outcome::Skipped, 0).unwrap();
    chats::delete(&conn, "c").unwrap();
    assert_eq!(conn.query_row("SELECT COUNT(*) FROM memory_digests", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
}

#[test]
fn the_idle_setting_reads_minutes_or_off() {
    for (value, expected) in [(None, Ok(Some(30 * MIN))), (Some("45"), Ok(Some(45 * MIN))), (Some("0"), Ok(None)), (Some("off"), Ok(None))] {
        match value {
            Some(v) => std::env::set_var("MEMORY_DIGEST_MINUTES", v),
            None => std::env::remove_var("MEMORY_DIGEST_MINUTES"),
        }
        assert_eq!(idle_from_env(), expected, "{value:?}");
    }
    std::env::set_var("MEMORY_DIGEST_MINUTES", "soon");
    assert!(idle_from_env().is_err());
    std::env::remove_var("MEMORY_DIGEST_MINUTES");
}

#[test]
fn memory_names_follow_the_workspaces_rule() {
    for good in ["user-profile", "a", "0-x", &"x".repeat(64)] {
        assert!(valid_name(good), "{good}");
    }
    for bad in ["", "-x", "A", "a_b", "../x", "a/b", "index.md", &"x".repeat(65)] {
        assert!(!valid_name(bad), "{bad}");
    }
}

/// A workspace that answers every request with `status` and `body`, and keeps the requests it got.
async fn sidecar(status: &'static str, body: &'static str) -> (Arc<Workspace>, Arc<std::sync::Mutex<Vec<String>>>) {
    use rocket::tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = rocket::tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let kept = seen.clone();
    rocket::tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 65536];
            let n = socket.read(&mut buf).await.unwrap_or(0);
            kept.lock().unwrap().push(String::from_utf8_lossy(&buf[..n]).into_owned());
            let response = format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            socket.write_all(response.as_bytes()).await.unwrap();
        }
    });
    (Arc::new(Workspace::new(&url, "x")), seen)
}

#[rocket::async_test]
async fn a_sweep_sends_quiet_chats_to_the_workspace_and_records_what_it_saved() {
    let store = Arc::new(Store::memory());
    let old = now_ms() - 2 * IDLE;
    chat(&store.conn(), "c", "jammy", old, &[("user", "Call me Az", none())]);
    let (workspace, seen) = sidecar("200 OK", r#"{"saved":[{"name":"user-profile","updated":true}],"note":"updated user-profile","model":"hy4"}"#).await;
    sweep(&store, &workspace, IDLE).await;
    let requests = seen.lock().unwrap().clone();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].starts_with("POST /memory/digest") && requests[0].contains("Call me Az"), "{}", requests[0]);
    let shown = recent(&store.conn()).unwrap();
    assert_eq!((shown[0]["note"].as_str(), shown[0]["saved"][0]["updated"].as_bool()), (Some("updated user-profile"), Some(true)));
    sweep(&store, &workspace, IDLE).await;
    assert_eq!(seen.lock().unwrap().len(), 1, "nothing new, nothing sent");
}

#[rocket::async_test]
async fn a_provider_error_is_recorded_as_it_came() {
    let store = Arc::new(Store::memory());
    chat(&store.conn(), "c", "jammy", now_ms() - 2 * IDLE, &[("user", "hello", none())]);
    let (workspace, _) = sidecar("502 Bad Gateway", r#"{"error":"The model provider returned 401: bad key","model":"hy4"}"#).await;
    sweep(&store, &workspace, IDLE).await;
    assert_eq!(recent(&store.conn()).unwrap()[0]["error"], "The model provider returned 401: bad key");
}

#[rocket::async_test]
async fn an_unreachable_workspace_leaves_the_chat_for_later() {
    let store = Arc::new(Store::memory());
    chat(&store.conn(), "c", "jammy", now_ms() - 2 * IDLE, &[("user", "hello", none())]);
    let workspace = Workspace::new("http://127.0.0.1:9", "x");
    sweep(&store, &workspace, IDLE).await;
    assert!(next_pending(&store.conn(), now_ms(), IDLE).unwrap().is_some());
}

#[rocket::async_test]
async fn the_tab_lists_the_workspaces_memories_with_the_settings_and_latest_reads() {
    let store = Arc::new(Store::memory());
    chat(&store.conn(), "c", "jammy", 0, &[("user", "hello", none())]);
    let pending = Pending { chat_id: "c".into(), updated: 0, count: 1, body: None };
    record(&store.conn(), &pending, &Outcome::Done(json!({ "saved": [{ "name": "pets", "updated": false }], "note": "", "model": "hy4" })), 5).unwrap();
    let (workspace, seen) = sidecar("200 OK", r#"{"memories":[{"name":"pets","description":"The user's pets","size":20,"modified":1,"auto":{"chat_id":"c"}}],"digest_model":"hy4"}"#).await;
    let rocket = rocket::build()
        .manage(Some(workspace))
        .manage(MemoryTab::new(Some(store), Some(IDLE)))
        .mount("/api/memory", routes![list, read, write, remove]);
    let client = rocket::local::asynchronous::Client::tracked(rocket).await.unwrap();
    let response = client.get("/api/memory").dispatch().await;
    assert_eq!(response.status(), Status::Ok);
    let value: Value = serde_json::from_str(&response.into_string().await.unwrap()).unwrap();
    assert_eq!(value["memories"][0]["name"], "pets");
    assert_eq!(value["auto"], json!({ "enabled": true, "idle_minutes": 30 }));
    assert_eq!(value["recent"][0]["saved"][0]["name"], "pets");
    assert_eq!(client.get("/api/memory/..%2Fx").dispatch().await.status(), Status::NotFound);
    let response = client.put("/api/memory/pets").body(r#"{"description":"d","content":"c","extra":1}"#).dispatch().await;
    assert_eq!(response.status(), Status::Ok);
    let last = seen.lock().unwrap().last().cloned().unwrap();
    assert!(last.starts_with("PUT /memory/pets") && last.ends_with(r#"{"content":"c","description":"d"}"#), "{last}");
}
