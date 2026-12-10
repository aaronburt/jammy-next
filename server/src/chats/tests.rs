use super::*;
use rocket::http::Status;
use rocket::local::asynchronous::Client;

fn chat(title: &str, messages: Value) -> Value {
    json!({ "id": "c1", "title": title, "created": 1000, "updated": 2000, "messages": messages, "unreadReply": true })
}

fn hello() -> Value {
    json!([
        { "id": "m1", "role": "user", "content": "Hello", "t": 1000, "refs": [{ "kind": "image", "key": "0123456789abcdef0123456789abcdef", "title": "cat.png", "size": 10 }] },
        { "id": "m2", "role": "assistant", "content": "Hi!", "t": 1100, "tt": [], "ms": 50, "reasoning": "greet" }
    ])
}

#[test]
fn a_chat_round_trips_with_the_fields_the_server_does_not_know() {
    let store = Store::memory();
    let rev = put(&mut store.conn(), "c1", &chat("Greeting", hello()), None).unwrap();
    let stored = load(&store.conn(), "c1").unwrap().unwrap();
    assert_eq!(stored["rev"], rev);
    assert_eq!(stored["title"], "Greeting");
    assert_eq!(stored["source"], "jammy");
    assert_eq!(stored["pinned"], false);
    assert_eq!(stored["unreadReply"], true);
    assert_eq!(stored["messages"][0]["refs"][0]["title"], "cat.png");
    assert_eq!(stored["messages"][1]["reasoning"], "greet");
    assert_eq!(stored["messages"][1]["t"], 1100);
    assert_eq!(stored["messages"].as_array().unwrap().len(), 2);
}

#[test]
fn list_returns_every_id_and_only_the_chats_changed_since_a_revision() {
    let store = Store::memory();
    let first = put(&mut store.conn(), "c1", &chat("One", hello()), None).unwrap();
    let mut second = chat("Two", json!([]));
    second["id"] = json!("c2");
    put(&mut store.conn(), "c2", &second, None).unwrap();
    let all = list(&store.conn(), 0).unwrap();
    assert_eq!(all["chats"].as_array().unwrap().len(), 2);
    let newer = list(&store.conn(), first).unwrap();
    assert_eq!(newer["ids"].as_array().unwrap().len(), 2);
    assert_eq!(newer["chats"].as_array().unwrap().len(), 1);
    assert_eq!(newer["chats"][0]["id"], "c2");
}

#[test]
fn an_edit_needs_the_current_revision_and_a_stale_one_gets_the_stored_chat() {
    let store = Store::memory();
    let rev = put(&mut store.conn(), "c1", &chat("One", hello()), None).unwrap();
    let edited = put(&mut store.conn(), "c1", &chat("One", json!([hello()[0].clone()])), Some(rev)).unwrap();
    assert!(edited > rev);
    assert_eq!(load(&store.conn(), "c1").unwrap().unwrap()["messages"].as_array().unwrap().len(), 1, "an edit can cut messages");
    match put(&mut store.conn(), "c1", &chat("Stale", hello()), Some(rev)) {
        Err(PutError::Conflict(current)) => assert_eq!(current["rev"], edited),
        other => panic!("expected a conflict, got {other:?}"),
    }
    assert!(matches!(put(&mut store.conn(), "c1", &chat("Again", hello()), None), Err(PutError::Conflict(_))), "creating twice is a conflict");
}

#[test]
fn a_deleted_chat_is_gone_with_its_messages_and_an_edit_to_it_is_refused() {
    let store = Store::memory();
    let rev = put(&mut store.conn(), "c1", &chat("One", hello()), None).unwrap();
    assert!(delete(&store.conn(), "c1").unwrap());
    assert!(!delete(&store.conn(), "c1").unwrap());
    assert!(load(&store.conn(), "c1").unwrap().is_none());
    let count: i64 = store.conn().query_row("SELECT COUNT(*) FROM messages", [], |r| r.get(0)).unwrap();
    assert_eq!(count, 0);
    assert!(matches!(put(&mut store.conn(), "c1", &chat("One", hello()), Some(rev)), Err(PutError::Gone)));
}

#[test]
fn bad_chats_are_refused() {
    let store = Store::memory();
    for (id, body) in [
        ("c1", json!("text")),
        ("c1", json!({ "id": "other" })),
        ("bad id!", json!({})),
        ("c1", json!({ "messages": [{ "id": "m1", "role": "system", "content": "x" }] })),
        ("c1", json!({ "messages": [{ "id": "m1", "role": "user", "content": 5 }] })),
        ("c1", json!({ "messages": [{ "id": "m1", "role": "user", "content": "a" }, { "id": "m1", "role": "user", "content": "b" }] })),
        ("c1", json!({ "source": "elsewhere" })),
    ] {
        assert!(matches!(put(&mut store.conn(), id, &body, None), Err(PutError::Invalid(_))), "{id} {body}");
    }
}

#[test]
fn appending_creates_the_chat_once_and_marks_it_unread() {
    let store = Store::memory();
    let message = |id: &str| json!({ "id": id, "role": "user", "content": id });
    let id = append(&mut store.conn(), None, "Backups", "scheduled", &[message("a")]).unwrap();
    let again = append(&mut store.conn(), Some(&id), "Backups", "scheduled", &[message("b"), message("c")]).unwrap();
    assert_eq!(id, again);
    let stored = load(&store.conn(), &id).unwrap().unwrap();
    assert_eq!(stored["source"], "scheduled");
    assert_eq!(stored["unreadReply"], true);
    let order: Vec<&str> = stored["messages"].as_array().unwrap().iter().map(|m| m["content"].as_str().unwrap()).collect();
    assert_eq!(order, ["a", "b", "c"]);
    delete(&store.conn(), &id).unwrap();
    let fresh = append(&mut store.conn(), Some(&id), "Backups", "scheduled", &[message("d")]).unwrap();
    assert_ne!(fresh, id, "a deleted chat is made again");
}

#[test]
fn a_finished_reply_is_written_only_while_the_message_still_waits_for_it() {
    let store = Store::memory();
    let reply = "0123456789abcdef0123456789abcdef";
    let waiting = json!([{ "id": "m1", "role": "user", "content": "Hi" }, { "id": "m2", "role": "assistant", "content": "", "t": 5000, "reply": reply, "tt": [] }]);
    put(&mut store.conn(), "c1", &chat("One", waiting), None).unwrap();
    let build = |started: i64| {
        assert_eq!(started, 5000);
        let mut fields = Map::new();
        fields.insert("ms".into(), json!(20));
        ("Done.".to_owned(), fields)
    };
    assert!(!finish_reply(&mut store.conn(), "c1", "m2", "ffffffffffffffffffffffffffffffff", build).unwrap(), "another reply's id");
    assert!(finish_reply(&mut store.conn(), "c1", "m2", reply, build).unwrap());
    let stored = load(&store.conn(), "c1").unwrap().unwrap();
    let message = &stored["messages"][1];
    assert_eq!(message["content"], "Done.");
    assert_eq!(message["ms"], 20);
    assert!(message.get("reply").is_none());
    assert_eq!(stored["unreadReply"], true);
    assert!(!finish_reply(&mut store.conn(), "c1", "m2", reply, build).unwrap(), "only once");
}

#[test]
fn unreferenced_attachments_are_swept_after_the_grace_period() {
    let store = Store::memory();
    let kept = "0123456789abcdef0123456789abcdef";
    let orphan = "fedcba9876543210fedcba9876543210";
    assert!(matches!(put_attachment(&store.conn(), kept, "data:image/png;base64,AAAA").unwrap(), Saved::Created));
    assert!(matches!(put_attachment(&store.conn(), kept, "data:image/png;base64,AAAA").unwrap(), Saved::Same));
    assert!(matches!(put_attachment(&store.conn(), kept, "other").unwrap(), Saved::Different));
    put_attachment(&store.conn(), orphan, "text").unwrap();
    put(&mut store.conn(), "c1", &chat("One", hello()), None).unwrap();
    assert_eq!(sweep_attachments(&store.conn(), now_ms()).unwrap(), 0, "young orphans stay");
    assert_eq!(sweep_attachments(&store.conn(), now_ms() + ORPHAN_GRACE_MS + 1000).unwrap(), 1);
    assert!(get_attachment(&store.conn(), kept).unwrap().is_some());
    assert!(get_attachment(&store.conn(), orphan).unwrap().is_none());
}

async fn client(store: Option<Arc<Store>>) -> Client {
    Client::tracked(
        rocket::build()
            .manage(Chats::new(store))
            .mount("/api/chats", routes![index, read, write, remove])
            .mount("/api/attachments", routes![attachment, save_attachment]),
    )
    .await
    .unwrap()
}

#[rocket::async_test]
async fn the_http_api_creates_lists_edits_and_deletes_chats() {
    let client = client(Some(Arc::new(Store::memory()))).await;
    let created = client.put("/api/chats/c1").body(json!({ "base": null, "chat": chat("One", hello()) }).to_string()).dispatch().await;
    assert_eq!(created.status(), Status::Ok);
    let rev = created.into_string().await.map(|b| serde_json::from_str::<Value>(&b).unwrap()).unwrap()["rev"].as_i64().unwrap();
    let listed: Value = client.get("/api/chats").dispatch().await.into_string().await.map(|b| serde_json::from_str(&b).unwrap()).unwrap();
    assert_eq!(listed["chats"][0]["title"], "One");
    let since: Value = client.get(format!("/api/chats?since={rev}")).dispatch().await.into_string().await.map(|b| serde_json::from_str(&b).unwrap()).unwrap();
    assert_eq!(since["chats"].as_array().unwrap().len(), 0);
    assert_eq!(since["ids"], json!(["c1"]));
    let stale = client.put("/api/chats/c1").body(json!({ "base": rev - 1, "chat": chat("Two", hello()) }).to_string()).dispatch().await;
    assert_eq!(stale.status(), Status::Conflict);
    assert_eq!(stale.into_string().await.map(|b| serde_json::from_str::<Value>(&b).unwrap()).unwrap()["chat"]["title"], "One");
    let edited = client.put("/api/chats/c1").body(json!({ "base": rev, "chat": chat("Two", hello()) }).to_string()).dispatch().await;
    assert_eq!(edited.status(), Status::Ok);
    let one: Value = client.get("/api/chats/c1").dispatch().await.into_string().await.map(|b| serde_json::from_str(&b).unwrap()).unwrap();
    assert_eq!(one["title"], "Two");
    assert_eq!(client.put("/api/chats/c1").body("nope").dispatch().await.status(), Status::BadRequest);
    assert_eq!(client.delete("/api/chats/c1").dispatch().await.status(), Status::NoContent);
    assert_eq!(client.get("/api/chats/c1").dispatch().await.status(), Status::NotFound);
    assert_eq!(client.delete("/api/chats/c1").dispatch().await.status(), Status::NotFound);
}

#[rocket::async_test]
async fn attachments_are_saved_once_and_read_back() {
    let client = client(Some(Arc::new(Store::memory()))).await;
    let key = "/api/attachments/0123456789abcdef0123456789abcdef";
    assert_eq!(client.put(key).body("hello").dispatch().await.status(), Status::Created);
    assert_eq!(client.put(key).body("hello").dispatch().await.status(), Status::NoContent);
    assert_eq!(client.put(key).body("changed").dispatch().await.status(), Status::Conflict);
    assert_eq!(client.get(key).dispatch().await.into_string().await.unwrap(), "hello");
    assert_eq!(client.get("/api/attachments/nope").dispatch().await.status(), Status::NotFound);
}

#[rocket::async_test]
async fn without_a_data_folder_the_api_says_so() {
    let client = client(None).await;
    let response = client.get("/api/chats").dispatch().await;
    assert_eq!(response.status(), Status::ServiceUnavailable);
    assert!(response.into_string().await.unwrap().contains("JAMMY_DATA_DIR"));
}
