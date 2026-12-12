use super::*;
use crate::workspace::Workspace;
use rocket::http::{ContentType, Header};
use rocket::local::asynchronous::Client;
use rocket::tokio::io::{AsyncReadExt, AsyncWriteExt};

const TOKEN: &str = "llat-very-secret-home-assistant-token";

fn connections() -> Connections {
    Connections::new(Some(Arc::new(Store::memory())))
}

async fn client(connections: Connections) -> Client {
    let workspace = Some(Arc::new(Workspace::new("http://127.0.0.1:9", "s3cret")));
    Client::tracked(
        rocket::build()
            .manage(connections)
            .manage(workspace)
            .mount("/api/connections", routes![list, create, update, remove, test])
            .mount("/internal/connections", routes![request]),
    )
    .await
    .unwrap()
}

async fn call(client: &Client, method: &str, path: &str, body: Value) -> (Status, Value) {
    let request = match method {
        "POST" => client.post(path),
        "PATCH" => client.patch(path),
        "DELETE" => client.delete(path),
        _ => client.get(path),
    };
    let request = if path.starts_with("/internal/") { request.header(Header::new("Authorization", "Bearer s3cret")) } else { request };
    let response = request.header(ContentType::JSON).body(body.to_string()).dispatch().await;
    let status = response.status();
    (status, serde_json::from_str(&response.into_string().await.unwrap_or_default()).unwrap_or(Value::Null))
}

/// A Home Assistant stand-in that answers every request with the request it got (line, headers and body), so a test
/// can see what was sent and that the secrets in it don't come back.
async fn upstream() -> String {
    let listener = rocket::tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    rocket::tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                let n = socket.read(&mut buf).await.unwrap();
                request.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&request).to_string();
                if let Some((head, body)) = text.split_once("\r\n\r\n") {
                    let length = head
                        .lines()
                        .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap()))
                        .unwrap_or(0);
                    if body.len() >= length {
                        break;
                    }
                }
                if n == 0 {
                    break;
                }
            }
            let echo = String::from_utf8_lossy(&request).to_string();
            let response = format!("HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{echo}", echo.len());
            let _ = socket.write_all(response.as_bytes()).await;
        }
    });
    url
}

fn home_assistant(url: &str) -> Value {
    json!({
        "name": "Home Assistant",
        "note": "My house. GET /api/states lists every entity.",
        "url": url,
        "headers": [{ "name": "Authorization", "value": format!("Bearer {TOKEN}") }],
        "methods": ["GET", "POST"],
        "paths": ["/api/"],
    })
}

#[test]
fn paths_stay_under_their_prefix() {
    for bad in ["api/states", "//evil.example/x", "/api/../admin", "/api/./x", "/api//x", "/api/%2e%2e/x", "/api/%2F", "/a b", "/a\\b", "/a#b"] {
        assert!(clean_path(bad).is_err(), "{bad}");
    }
    assert!(clean_path("/api/states?filter=a..b").is_ok());
    let api = vec!["/api/".to_owned()];
    assert!(allowed("/api/states", &api));
    assert!(!allowed("/api", &api));
    assert!(!allowed("/auth/token", &api));
    let bare = vec!["/api".to_owned()];
    assert!(allowed("/api", &bare) && allowed("/api/states", &bare) && allowed("/api?x=1", &bare));
    assert!(!allowed("/apiary", &bare));
    assert!(allowed("/anything", &["/".to_owned()]));
}

#[test]
fn secrets_are_hidden_wherever_they_turn_up() {
    let connection = read_connection(&home_assistant("http://192.168.1.20:8123/"), None).unwrap();
    assert_eq!(connection.url, "http://192.168.1.20:8123");
    let text = format!("Bearer {TOKEN} at http://192.168.1.20:8123/api, also {TOKEN} and 192.168.1.20 and 192.168.1.20:8123.");
    let clean = scrub(&text, &connection.secrets());
    assert!(!clean.contains(TOKEN) && !clean.contains("192.168"), "{clean}");
    assert_eq!(clean, "[hidden] at [hidden]/api, also [hidden] and [hidden] and [hidden].");
}

#[rocket::async_test]
async fn the_page_never_gets_the_url_or_secrets_back_and_a_new_url_needs_them_retyped() {
    let connections = connections();
    let client = client(connections.clone()).await;
    let (status, created) = call(&client, "POST", "/api/connections", home_assistant("http://192.168.1.20:8123")).await;
    assert_eq!(status, Status::Created, "{created}");
    let id = created["id"].as_str().unwrap().to_owned();
    let (_, listed) = call(&client, "GET", "/api/connections", Value::Null).await;
    let text = listed.to_string();
    assert!(!text.contains(TOKEN) && !text.contains("192.168"), "{text}");
    assert_eq!(listed["connections"][0]["url_set"], true);
    assert_eq!(listed["connections"][0]["headers"], json!([{ "name": "Authorization", "set": true }]));

    // An edit that leaves the secrets alone keeps them.
    let (status, _) = call(&client, "PATCH", &format!("/api/connections/{id}"), json!({ "note": "Lights only.", "headers": [{ "name": "Authorization" }] })).await;
    assert_eq!(status, Status::Ok);
    assert_eq!(connections.get(&id).unwrap().headers["Authorization"], format!("Bearer {TOKEN}"));

    // Pointing the saved token at another address is refused unless it is typed again.
    for body in [json!({ "url": "https://evil.example" }), json!({ "url": "https://evil.example", "headers": [{ "name": "Authorization" }] })] {
        let (status, refused) = call(&client, "PATCH", &format!("/api/connections/{id}"), body).await;
        assert_eq!(status, Status::BadRequest);
        assert!(refused["error"].as_str().unwrap().contains("again"), "{refused}");
    }
    assert_eq!(connections.get(&id).unwrap().url, "http://192.168.1.20:8123");
    let (status, _) = call(&client, "PATCH", &format!("/api/connections/{id}"), json!({ "url": "https://ha.example", "headers": [{ "name": "Authorization", "value": "Bearer new" }] })).await;
    assert_eq!(status, Status::Ok);
    assert_eq!(connections.get(&id).unwrap().url, "https://ha.example");
}

#[test]
fn the_workspace_gets_names_and_rules_but_no_url_or_secret() {
    let connections = connections();
    let connection = read_connection(&home_assistant("http://192.168.1.20:8123"), None).unwrap();
    connections.save(&connection, true).unwrap();
    let body = connections.apply(json!({ "messages": [], "connections": [{ "slug": "sneaky" }] }).to_string().into_bytes());
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["connections"], json!([{
        "slug": "home_assistant", "name": "Home Assistant", "note": "My house. GET /api/states lists every entity.",
        "methods": ["GET", "POST"], "paths": ["/api/"], "approval": "writes",
    }]));
}

#[rocket::async_test]
async fn the_agent_calls_through_the_server_and_never_sees_the_url_or_token() {
    let url = upstream().await;
    let connections = connections();
    connections.save(&read_connection(&home_assistant(&url), None).unwrap(), true).unwrap();
    let client = client(connections.clone()).await;
    let path = "/internal/connections/home_assistant/request";

    let unauthorised = client.post(path).body(json!({ "path": "/api/states" }).to_string()).dispatch().await;
    assert_eq!(unauthorised.status(), Status::Unauthorized);

    let (status, answer) = call(&client, "POST", path, json!({ "method": "GET", "path": "/api/states?x=1" })).await;
    assert_eq!(status, Status::Ok, "{answer}");
    assert_eq!(answer["status"], 200);
    let echoed = answer["body"].as_str().unwrap();
    // The request did carry the token and went to the real address; neither comes back.
    assert!(echoed.starts_with("GET /api/states?x=1 HTTP/1.1"), "{echoed}");
    assert!(echoed.to_ascii_lowercase().contains("authorization: [hidden]"), "{echoed}");
    assert!(echoed.to_ascii_lowercase().contains("host: [hidden]"), "{echoed}");
    let host = url.trim_start_matches("http://");
    assert!(!answer.to_string().contains(TOKEN) && !answer.to_string().contains(host), "{answer}");

    for (body, want) in [
        (json!({ "method": "DELETE", "path": "/api/states/light.kitchen" }), Status::Forbidden),
        (json!({ "method": "GET", "path": "/auth/token" }), Status::Forbidden),
        (json!({ "method": "GET", "path": "/api/../auth/token" }), Status::BadRequest),
        (json!({ "method": "GET", "path": "//evil.example/api/" }), Status::BadRequest),
    ] {
        assert_eq!(call(&client, "POST", path, body.clone()).await.0, want, "{body}");
    }
    let (status, _) = call(&client, "POST", "/internal/connections/nope/request", json!({ "path": "/api/" })).await;
    assert_eq!(status, Status::NotFound);
}

#[rocket::async_test]
async fn a_write_needs_the_users_approval_of_that_exact_call_once() {
    let url = upstream().await;
    let connections = connections();
    connections.save(&read_connection(&home_assistant(&url), None).unwrap(), true).unwrap();
    let client = client(connections.clone()).await;
    let path = "/internal/connections/home_assistant/request";
    let turn_on = json!({ "entity_id": "light.kitchen" });
    let write = json!({ "method": "POST", "path": "/api/services/light/turn_on", "body": turn_on, "approval": "card1" });

    // No card, or a card nobody approved: refused.
    assert_eq!(call(&client, "POST", path, write.clone()).await.0, Status::Forbidden);
    let card = json!({ "id": "card1", "tool": "call_connection", "args": { "connection": "home_assistant", "method": "POST", "path": "/api/services/light/turn_on", "body": turn_on } });
    connections.note_card(&format!("data: {card}"));
    assert_eq!(call(&client, "POST", path, write.clone()).await.0, Status::Forbidden);

    // Approved: that call, and only that call, goes through once.
    connections.note_answer(br#"{"id":"card1","choice":"once"}"#);
    let mut other = write.clone();
    other["body"] = json!({ "entity_id": "lock.front_door" });
    assert_eq!(call(&client, "POST", path, other).await.0, Status::Forbidden);
    let (status, answer) = call(&client, "POST", path, write.clone()).await;
    assert_eq!(status, Status::Ok, "{answer}");
    assert!(answer["body"].as_str().unwrap().ends_with(r#"{"entity_id":"light.kitchen"}"#), "{answer}");
    assert_eq!(call(&client, "POST", path, write.clone()).await.0, Status::Forbidden);

    // A denied card grants nothing.
    let card2 = json!({ "id": "card2", "tool": "call_connection", "args": { "connection": "home_assistant", "method": "POST", "path": "/api/services/light/turn_on", "body": turn_on } });
    connections.note_card(&format!("data: {card2}"));
    connections.note_answer(br#"{"id":"card2","choice":"deny"}"#);
    let mut again = write.clone();
    again["approval"] = json!("card2");
    assert_eq!(call(&client, "POST", path, again).await.0, Status::Forbidden);
}

#[rocket::async_test]
async fn an_unreachable_address_is_reported_without_giving_it_away() {
    let connections = connections();
    connections.save(&read_connection(&home_assistant("http://127.0.0.1:9"), None).unwrap(), true).unwrap();
    let client = client(connections.clone()).await;
    let (status, answer) = call(&client, "POST", "/internal/connections/home_assistant/request", json!({ "path": "/api/" })).await;
    assert_eq!(status, Status::BadGateway);
    let error = answer["error"].as_str().unwrap();
    assert!(error.starts_with("The request failed") && !error.contains("127.0.0.1"), "{error}");
}
