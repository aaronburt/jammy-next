use super::*;
use rocket::http::{ContentType, Header, Status};
use rocket::local::blocking::Client as TestClient;

const LOGIN: &str = r#"<html><script id="jammy-config" type="application/json">{}</script></html>"#;
const PASSWORD: &str = "correct horse battery";

#[get("/")]
fn home() -> &'static str {
    "home"
}

#[get("/secret")]
fn secret() -> &'static str {
    "secret"
}

#[post("/secret")]
fn change() -> &'static str {
    "changed"
}

#[get("/jobs")]
fn internal() -> &'static str {
    "internal"
}

fn app(auth: Auth) -> TestClient {
    let auth = Arc::new(auth);
    let (pages, api) = routes();
    let rocket = rocket::build()
        .attach(auth.fairing())
        .manage(auth)
        .mount("/", routes![home])
        .mount("/", pages)
        .mount("/api", api)
        .mount("/api", routes![secret, change])
        .mount("/internal", routes![internal]);
    TestClient::untracked(rocket).unwrap()
}

fn password_auth(store: Option<Arc<Store>>) -> Auth {
    Auth::new(Some(PASSWORD.into()), None, false, None, store, LOGIN).unwrap()
}

fn sign_in<'c>(client: &'c TestClient, password: &str) -> rocket::local::blocking::LocalResponse<'c> {
    client.post("/api/login").header(ContentType::JSON).body(json!({ "password": password }).to_string()).dispatch()
}

#[test]
fn without_a_session_the_api_answers_401_and_the_page_goes_to_login() {
    let client = app(password_auth(None));
    let res = client.get("/api/secret").dispatch();
    assert_eq!(res.status(), Status::Unauthorized);
    assert_eq!(res.headers().get_one("X-Jammy-Login"), Some("required"));
    assert_eq!(client.post("/api/secret").dispatch().status(), Status::Unauthorized);

    let res = client.get("/").dispatch();
    assert_eq!(res.status(), Status::SeeOther);
    assert_eq!(res.headers().get_one("Location"), Some("/login"));

    let res = client.get("/?chat=abc").dispatch();
    assert_eq!(res.headers().get_one("Location"), Some("/login?next=%2F%3Fchat%3Dabc"));

    let res = client.get("/login").dispatch();
    assert_eq!(res.status(), Status::Ok);
    assert_eq!(res.headers().get_one("Cache-Control"), Some("no-store"));
    assert!(res.into_string().unwrap().contains(r#"{"password":true,"proxy":false}"#));
}

#[test]
fn internal_routes_are_left_to_their_own_token_check() {
    let client = app(password_auth(None));
    assert_eq!(client.get("/internal/jobs").dispatch().into_string().unwrap(), "internal");
}

#[test]
fn the_right_password_gives_a_session_cookie_that_opens_everything_until_sign_out() {
    let store = Arc::new(Store::memory());
    let client = app(password_auth(Some(store.clone())));
    let res = sign_in(&client, PASSWORD);
    assert_eq!(res.status(), Status::Ok);
    let cookie = res.cookies().get(COOKIE).unwrap().clone().into_owned();
    assert_eq!(cookie.http_only(), Some(true));
    assert_eq!(cookie.same_site(), Some(SameSite::Lax));
    assert_ne!(cookie.secure(), Some(true));
    assert_eq!(cookie.path(), Some("/"));

    assert_eq!(client.get("/api/secret").cookie(cookie.clone()).dispatch().into_string().unwrap(), "secret");
    assert_eq!(client.get("/").cookie(cookie.clone()).dispatch().into_string().unwrap(), "home");
    let res = client.get("/login").cookie(cookie.clone()).dispatch();
    assert_eq!(res.headers().get_one("Location"), Some("/"));

    // The store keeps only a hash of the cookie value.
    let stored: String = store.conn().query_row("SELECT id FROM sessions", [], |r| r.get(0)).unwrap();
    assert_ne!(stored, cookie.value());

    assert_eq!(client.post("/api/logout").cookie(cookie.clone()).dispatch().status(), Status::Ok);
    assert_eq!(client.get("/api/secret").cookie(cookie).dispatch().status(), Status::Unauthorized);
}

#[test]
fn the_cookie_is_secure_behind_https_or_when_forced() {
    let client = app(password_auth(None));
    let res = client
        .post("/api/login")
        .header(ContentType::JSON)
        .header(Header::new("X-Forwarded-Proto", "https"))
        .body(json!({ "password": PASSWORD }).to_string())
        .dispatch();
    assert_eq!(res.cookies().get(COOKIE).unwrap().secure(), Some(true));

    let client = app(Auth::new(Some(PASSWORD.into()), None, false, Some(true), None, LOGIN).unwrap());
    assert_eq!(sign_in(&client, PASSWORD).cookies().get(COOKIE).unwrap().secure(), Some(true));
}

#[test]
fn a_made_up_or_expired_cookie_is_refused() {
    let sessions = Sessions { store: Some(Arc::new(Store::memory())), memory: Mutex::default() };
    let token = sessions.create(1_000).unwrap();
    assert!(sessions.valid(&token, 1_001));
    assert!(!sessions.valid(&token, 1_000 + SESSION_DAYS * 86_400));
    assert!(!sessions.valid(&"0".repeat(64), 1_001));
    assert!(!sessions.valid("not hex", 1_001));

    let client = app(password_auth(None));
    let res = client.get("/api/secret").cookie(Cookie::new(COOKIE, "a".repeat(64))).dispatch();
    assert_eq!(res.status(), Status::Unauthorized);
}

#[test]
fn wrong_passwords_are_refused_and_rate_limited_per_client() {
    let client = app(password_auth(None));
    for _ in 0..PER_CLIENT {
        let res = sign_in(&client, "wrong password!");
        assert_eq!(res.status(), Status::Unauthorized);
        assert!(res.cookies().get(COOKIE).is_none());
    }
    let res = sign_in(&client, PASSWORD);
    assert_eq!(res.status(), Status::TooManyRequests);
    assert!(res.into_string().unwrap().contains("Try again in"));
}

#[test]
fn the_limiter_counts_per_client_and_in_total_over_a_window() {
    let mut limiter = Limiter::default();
    for _ in 0..PER_CLIENT {
        assert_eq!(limiter.wait("a", 100), None);
        limiter.failed("a", 100);
    }
    assert_eq!(limiter.wait("a", 100), Some(WINDOW));
    assert_eq!(limiter.wait("b", 100), None);
    assert_eq!(limiter.wait("a", 100 + WINDOW), None);

    let mut limiter = Limiter::default();
    for n in 0..IN_TOTAL {
        limiter.failed(&format!("client {n}"), 100);
    }
    assert!(limiter.wait("someone new", 101).is_some());
    assert_eq!(limiter.wait("someone new", 100 + WINDOW), None);

    let mut limiter = Limiter::default();
    limiter.failed("a", 100);
    limiter.succeeded("a");
    assert!(limiter.clients.is_empty());
}

#[test]
fn cross_site_requests_that_change_things_are_refused_even_when_signed_in() {
    let client = app(Auth::new(None, None, true, None, None, LOGIN).unwrap());
    assert_eq!(client.post("/api/secret").header(Header::new("Sec-Fetch-Site", "cross-site")).dispatch().status(), Status::Forbidden);
    assert_eq!(client.post("/api/secret").header(Header::new("Sec-Fetch-Site", "same-site")).dispatch().status(), Status::Forbidden);
    assert_eq!(client.post("/api/secret").header(Header::new("Sec-Fetch-Site", "same-origin")).dispatch().status(), Status::Ok);
    assert_eq!(client.get("/api/secret").header(Header::new("Sec-Fetch-Site", "cross-site")).dispatch().status(), Status::Ok);
    assert_eq!(
        client.post("/api/login").header(Header::new("Sec-Fetch-Site", "cross-site")).dispatch().status(),
        Status::Forbidden
    );
}

#[test]
fn a_trusted_proxy_header_lets_requests_in() {
    let client = app(Auth::new(None, Some("Remote-User".into()), false, None, None, LOGIN).unwrap());
    assert_eq!(client.get("/api/secret").dispatch().status(), Status::Unauthorized);
    assert_eq!(client.get("/api/secret").header(Header::new("Remote-User", " ")).dispatch().status(), Status::Unauthorized);
    assert_eq!(client.get("/api/secret").header(Header::new("remote-user", "aaron")).dispatch().status(), Status::Ok);
    assert_eq!(sign_in(&client, PASSWORD).status(), Status::NotFound);
}

#[test]
fn with_nothing_set_jammy_stays_locked() {
    let auth = Auth::new(None, None, false, None, None, LOGIN).unwrap();
    assert!(!auth.sign_out());
    let client = app(auth);
    assert_eq!(client.get("/api/secret").dispatch().status(), Status::Unauthorized);
    assert_eq!(client.get("/").dispatch().status(), Status::SeeOther);
    assert!(client.get("/login").dispatch().into_string().unwrap().contains(r#"{"password":false,"proxy":false}"#));
}

#[test]
fn bad_settings_stop_jammy_from_starting() {
    assert!(Auth::new(Some("short".into()), None, false, None, None, LOGIN).is_err());
    assert!(Auth::new(Some(PASSWORD.into()), None, true, None, None, LOGIN).is_err());
    assert!(Auth::new(None, Some("Remote User".into()), false, None, None, LOGIN).is_err());
    assert!(Auth::new(Some(PASSWORD.into()), None, false, None, None, "<html></html>").is_err());
}

#[test]
fn changing_the_password_signs_every_browser_out() {
    let store = Arc::new(Store::memory());
    let first = password_auth(Some(store.clone()));
    let token = first.sessions.create(now()).unwrap();
    assert!(password_auth(Some(store.clone())).sessions.valid(&token, now()));

    let changed = Auth::new(Some("a different password".into()), None, false, None, Some(store.clone()), LOGIN).unwrap();
    assert!(!changed.sessions.valid(&token, now()));

    let stored: String = store.conn().query_row("SELECT value FROM settings WHERE key = 'auth_password'", [], |r| r.get(0)).unwrap();
    assert!(!stored.contains("different"));
}
