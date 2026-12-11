use super::*;
use crate::store::Store;
use rocket::local::asynchronous::Client;

/// `fixture.json` is a chat with an older text file, a reply with a tool line, a question card and a background
/// job update, a turn with a text file, an image and an `@` transcript, a stopped tool-only reply, and two steered
/// messages with a workspace upload and a quote. `expected.json` is what the page's `buildMessages` (in `reply.js`
/// before P12) returned for it.
const FIXTURE: &str = include_str!("fixture.json");
const EXPECTED: &str = include_str!("expected.json");

fn store_fixture() -> (Store, Value) {
    let fixture: Value = serde_json::from_str(FIXTURE).unwrap();
    let store = Store::memory();
    let chat = json!({ "id": "c1", "title": "Trip", "messages": fixture["messages"] });
    chats::put(&mut store.conn(), "c1", &chat, None).unwrap();
    for (key, data) in fixture["files"].as_object().unwrap() {
        chats::put_attachment(&store.conn(), key, data.as_str().unwrap()).unwrap();
    }
    let s = &fixture["settings"];
    Persona::from_value(&json!({ "persona": s["persona"], "prompt": s["prompt"], "name": s["name"] })).save(&store.conn()).unwrap();
    (store, fixture)
}

#[test]
fn the_server_builds_the_same_request_as_the_page_did() {
    let (store, fixture) = store_fixture();
    let body = build(&store.conn(), "c1", "a3", Some("gpt-x"), parse_effort(fixture["level"].as_str().unwrap()).unwrap()).unwrap();
    let expected: Value = serde_json::from_str(EXPECTED).unwrap();
    assert_eq!(body["messages"], expected);
    assert_eq!(body["reasoning_effort"], "medium");
    assert_eq!(body["stream"], true);
    assert_eq!(body["model"], "gpt-x");
    assert_eq!(body["chat_id"], "c1");
    assert_eq!(body["message_id"], "a3");
}

#[test]
fn auto_effort_is_medium_with_no_prompt_line_and_old_levels_still_read() {
    assert_eq!(effort(None), (AUTO_EFFORT, None));
    assert_eq!(effort(Some("high")).0, "high");
    // Anything else is Auto, including values the models don't accept.
    assert_eq!(effort(Some("ultra")), ("medium", None));
    assert_eq!(["quick", "deep", "critical"].map(parse_effort), [Some(Some("low")), Some(Some("medium")), Some(Some("high"))]);
    assert_eq!(["auto", "", " High "].map(parse_effort), [Some(None), Some(None), Some(Some("high"))]);
    assert_eq!(parse_effort("max"), None);
    let (store, _) = store_fixture();
    let system = |effort| build(&store.conn(), "c1", "a3", None, effort).unwrap()["messages"][0]["content"].as_str().unwrap().to_owned();
    assert!(system(Some("low")).contains("Effort: low."));
    assert!(!system(None).contains("Effort:"));
}

#[test]
fn a_reply_needs_its_chat_and_message_saved_and_its_attachments_present() {
    let (store, _) = store_fixture();
    assert!(build(&store.conn(), "nope", "a3", None, None).unwrap_err().contains("isn't saved"));
    assert!(build(&store.conn(), "c1", "u4", None, None).unwrap_err().contains("isn't saved"));
    let body = build(&store.conn(), "c1", "a3", Some("  "), None).unwrap();
    assert!(body.get("model").is_none());
    assert_eq!(body["reasoning_effort"], "medium");

    // A file in the last turn that the server lost stops the reply; an older one is just left out.
    store.conn().execute("DELETE FROM attachments WHERE id = 'cccccccccccccccccccccccccccccccc'", []).unwrap();
    let body = build(&store.conn(), "c1", "a3", None, None).unwrap();
    assert_eq!(body["messages"][1]["content"], "[Text attachment: \"old.txt\"]\n\nKeep this for later.");
    store.conn().execute("DELETE FROM attachments WHERE id = 'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb'", []).unwrap();
    assert!(build(&store.conn(), "c1", "a3", None, None).unwrap_err().contains("missing from the server"));
}

#[test]
fn files_over_the_budget_are_left_out_unless_they_belong_to_the_last_turn() {
    let read = |_: &str| Ok(Some("x".to_owned()));
    let big = |key: &str| json!({ "key": key, "kind": "file", "title": "big.txt", "size": 4 * 1024 * 1024 });
    let older = json!([
        { "role": "user", "content": "one", "refs": [big("11111111111111111111111111111111")] },
        { "role": "assistant", "content": "ok" },
        { "role": "user", "content": "two", "refs": [big("22222222222222222222222222222222")] },
    ]);
    let out = history(older.as_array().unwrap(), read).unwrap();
    assert_eq!(out[0]["content"], "[Text attachment: \"big.txt\"]\n\none");
    assert_eq!(out[2]["content"], "[Text attachment: \"big.txt\"]\nx\n[End of text attachment]\n\ntwo");
    let both = json!([{ "role": "user", "content": "two", "refs": [big("11111111111111111111111111111111"), big("22222222222222222222222222222222")] }]);
    assert!(history(both.as_array().unwrap(), read).unwrap_err().contains("too large"));
}

#[test]
fn tool_lines_and_question_cards_are_stripped_as_the_page_did() {
    // Each pair is a reply and what the page's `stripTools` made of it.
    let cases = [
        ("Here you go.\n\n{\n  \"question\": \"Pick one?\",\n  \"options\": [\"A\", \"B\"],\n  \"recommended\": \"b\"\n}\n", "Here you go.\n\nPick one?\n\n1. B (recommended)\n2. A"),
        ("Not a card:\n{\"question\":\"no mark\",\"options\":[\"A\"]}", "Not a card:\n{\"question\":\"no mark\",\"options\":[\"A\"]}"),
        ("```\n`🔧 shell: ls`\n```\nafter", "```\n\n```\nafter"),
        ("```json\n{\"question\":\"Inside?\",\"options\":[]}", "```json\n{\"question\":\"Inside?\",\"options\":[]}"),
        ("   `⚙️ mcp_github_search(\"x\")`  \nDone\n🧑‍💻 code\n✅ not a tool line because spaces in name", "Done\n\n✅ not a tool line because spaces in name"),
        ("```jammy-question\n{\"question\":\"First?\",\"options\":[\"Yes\",\"No\"]}\n```\n", "First?\n\n1. Yes\n2. No"),
    ];
    for (raw, stripped) in cases {
        assert_eq!(strip_tools(raw), stripped, "{raw:?}");
    }
}

#[test]
fn a_job_run_carries_its_earlier_runs() {
    let store = Store::memory();
    let earlier = [
        json!({ "id": "q1", "role": "user", "content": "Check the disk." }),
        json!({ "id": "r1", "role": "assistant", "content": "`🖥️ shell: df -h`\n/ is 41% full." }),
        json!({ "id": "q2", "role": "user", "content": "Check the disk." }),
        json!({ "id": "r2", "role": "assistant", "content": "", "error": "failed" }),
    ];
    let id = chats::append(&mut store.conn(), None, "Disk", "scheduled", &earlier).unwrap();
    let messages = for_job(&store.conn(), Some(&id), "Job rules", "Check the disk.");
    assert_eq!(
        Value::Array(messages),
        json!([
            { "role": "system", "content": "Job rules" },
            { "role": "user", "content": "Check the disk." },
            { "role": "assistant", "content": "/ is 41% full." },
            { "role": "user", "content": "Check the disk.\n\nCheck the disk." },
        ])
    );
    // A job whose chat is gone starts fresh.
    assert_eq!(for_job(&store.conn(), Some("gone"), "Job rules", "Hi").len(), 2);
}

#[test]
fn the_persona_defaults_until_saved_and_old_defaults_are_replaced() {
    let store = Store::memory();
    assert_eq!(Persona::load(&store.conn()).unwrap(), None);
    let old = json!({ "persona": false, "prompt": PREVIOUS_PERSONAS[0], "name": " Sam " });
    Persona::from_value(&old).save(&store.conn()).unwrap();
    let saved = Persona::load(&store.conn()).unwrap().unwrap();
    assert_eq!(saved, Persona { on: false, prompt: DEFAULT_PERSONA.into(), name: "Sam".into() });
    assert!(!saved.system(Some("low")).contains("Sam"));
    assert!(saved.system(Some("low")).starts_with("Effort: low."));
}

#[rocket::async_test]
async fn the_persona_api_reads_and_saves() {
    let store = std::sync::Arc::new(Store::memory());
    let rocket = rocket::build().manage(chats::Chats::new(Some(store))).mount("/api/persona", routes![read_persona, write_persona]);
    let client = Client::tracked(rocket).await.unwrap();
    let first: Value = serde_json::from_str(&client.get("/api/persona").dispatch().await.into_string().await.unwrap()).unwrap();
    assert_eq!(first["saved"], false);
    assert_eq!(first["prompt"], DEFAULT_PERSONA);
    assert_eq!(first["default"], DEFAULT_PERSONA);
    let response = client.put("/api/persona").body(r#"{"persona":true,"prompt":"Be terse.","name":"Ada"}"#).dispatch().await;
    assert_eq!(response.status(), Status::Ok);
    let after: Value = serde_json::from_str(&client.get("/api/persona").dispatch().await.into_string().await.unwrap()).unwrap();
    assert_eq!((after["saved"].clone(), after["prompt"].clone(), after["name"].clone()), (json!(true), json!("Be terse."), json!("Ada")));
    assert_eq!(client.put("/api/persona").body("[]").dispatch().await.status(), Status::BadRequest);
}

#[rocket::async_test]
async fn favourite_models_are_saved_trimmed_and_unique() {
    let store = std::sync::Arc::new(Store::memory());
    let rocket = rocket::build().manage(chats::Chats::new(Some(store))).mount("/api/models", routes![read_favourites, write_favourites]);
    let client = Client::tracked(rocket).await.unwrap();
    let read = || async { serde_json::from_str::<Value>(&client.get("/api/models/favourites").dispatch().await.into_string().await.unwrap()).unwrap() };
    assert_eq!(read().await, json!({ "favourites": [] }));
    let body = r#"{"favourites":[" opencode-go/kimi-k2 ","glm-5","glm-5","",7]}"#;
    assert_eq!(client.put("/api/models/favourites").body(body).dispatch().await.status(), Status::Ok);
    assert_eq!(read().await, json!({ "favourites": ["opencode-go/kimi-k2", "glm-5"] }));
    assert_eq!(client.put("/api/models/favourites").body("[]").dispatch().await.status(), Status::BadRequest);
}

#[test]
fn a_chat_is_routed_on_its_first_reply_and_keeps_the_route() {
    let store = Store::memory();
    let user = |id: &str| json!({ "id": id, "role": "user", "content": "my blood test results", "t": 1 });
    let reply = |id: &str, extra: Value| {
        let mut m = json!({ "id": id, "role": "assistant", "content": "ok", "t": 2 });
        m.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        m
    };
    let save = |id: &str, messages: Vec<Value>| chats::put(&mut store.conn(), id, &json!({ "id": id, "title": "t", "messages": messages }), None).unwrap();

    // The first reply asks the workspace to route; a picked model skips the router.
    save("c1", vec![user("u1"), reply("a1", json!({}))]);
    let body = build(&store.conn(), "c1", "a1", None, None).unwrap();
    assert_eq!((body["route"].clone(), body.get("model")), (json!(true), None));
    let body = build(&store.conn(), "c1", "a1", Some("kimi-k2"), None).unwrap();
    assert_eq!((body.get("route"), body["model"].clone()), (None, json!("kimi-k2")));

    // Later replies use the route the first one got, and a picked model still wins.
    let routed = json!({ "routed": { "model": "opencode-go/glm-5.3", "route": "private" } });
    save("c2", vec![user("u1"), reply("a1", routed), user("u2"), reply("a2", json!({}))]);
    let body = build(&store.conn(), "c2", "a2", None, None).unwrap();
    assert_eq!((body.get("route"), body["model"].clone()), (None, json!("opencode-go/glm-5.3")));
    // With the chat's route, so the router can move it up.
    assert_eq!(body["reroute"], json!({ "route": "private" }));
    let picked = build(&store.conn(), "c2", "a2", Some("kimi-k2"), None).unwrap();
    assert_eq!((picked["model"].clone(), picked.get("reroute")), (json!("kimi-k2"), None));

    // A chat moved up keeps its newest route; one that fell back to MODEL_NAME is sent with no route.
    let first = json!({ "routed": { "model": "ds", "route": "general", "change": "first" } });
    let up = json!({ "routed": { "model": "glm", "route": "private", "change": "up", "from": "general" } });
    save("c5", vec![user("u1"), reply("a1", first), user("u2"), reply("a2", up), user("u3"), reply("a3", json!({}))]);
    let body = build(&store.conn(), "c5", "a3", None, None).unwrap();
    assert_eq!((body["model"].clone(), body["reroute"].clone()), (json!("glm"), json!({ "route": "private" })));
    save("c6", vec![user("u1"), reply("a1", json!({ "routed": { "model": "default", "route": null } })), user("u2"), reply("a2", json!({}))]);
    assert_eq!(build(&store.conn(), "c6", "a2", None, None).unwrap()["reroute"], json!({ "route": null }));

    // On Auto the chat keeps the highest effort the router or the agent chose, even when a later reply says lower.
    let raised = json!({ "routed": { "model": "m", "route": "code", "effort": "low" }, "raised": [{ "from": "low", "to": "high", "reason": "r" }] });
    let later = json!({ "routed": { "model": "m", "route": "code", "change": "stay", "effort": "medium" } });
    save("c7", vec![user("u1"), reply("a1", raised), user("u2"), reply("a2", later), user("u3"), reply("a3", json!({}))]);
    assert_eq!(build(&store.conn(), "c7", "a3", None, None).unwrap()["reasoning_effort"], "high");

    // On Auto the router's effort for the chat is used; a picked effort wins, and the workspace is told which it is.
    let routed = json!({ "routed": { "model": "m", "route": "hard", "effort": "high" } });
    save("c4", vec![user("u1"), reply("a1", routed), user("u2"), reply("a2", json!({}))]);
    let auto = build(&store.conn(), "c4", "a2", None, None).unwrap();
    assert_eq!((auto["reasoning_effort"].clone(), auto["effort_auto"].clone()), (json!("high"), json!(true)));
    let picked = build(&store.conn(), "c4", "a2", None, Some("low")).unwrap();
    assert_eq!((picked["reasoning_effort"].clone(), picked.get("effort_auto")), (json!("low"), None));

    // A chat whose first reply had no route (routing was off, or a model was picked) stays on MODEL_NAME.
    save("c3", vec![user("u1"), reply("a1", json!({})), user("u2"), reply("a2", json!({}))]);
    let body = build(&store.conn(), "c3", "a2", None, None).unwrap();
    assert_eq!((body.get("route"), body.get("model")), (None, None));
}

#[test]
fn agent_slash_commands_reach_the_model_as_instructions_and_stay_as_typed_in_the_chat() {
    let read = |_: &str| Ok(None);
    let messages = json!([
        { "role": "user", "content": "/sh df -h /" },
        { "role": "assistant", "content": "Done." },
        { "role": "user", "content": "/etc/fstab looks odd" },
    ]);
    let out = history(messages.as_array().unwrap(), read).unwrap();
    let first = out[0]["content"].as_str().unwrap();
    assert!(first.starts_with("(Typed as /sh.)") && first.contains("```sh\ndf -h /\n```"), "{first}");
    assert_eq!(out[2]["content"], "/etc/fstab looks odd");
    assert_eq!(messages[0]["content"], "/sh df -h /");
}
