//! Sign-in for the page and every `/api` route.
//!
//! A request fairing checks each request before routing, so routes need no guards of their own: a request that is
//! not signed in is rewritten to `/auth/denied`, which answers 401 for the API and sends the page to `/login`.
//! `/internal/*` keeps its own `WORKSPACE_TOKEN` check, and `/healthz`, `/assets/*` and the login page are public.
//!
//! Three ways in, set in `.env`:
//! - `JAMMY_PASSWORD`: one password, a session cookie per browser kept in SQLite (or memory without
//!   `JAMMY_DATA_DIR`) for 30 days. Failed tries are rate limited.
//! - `JAMMY_AUTH_PROXY_HEADER`: a reverse proxy that signs people in sets this header, and any request carrying it
//!   is let in. Only safe when the port is reachable through that proxy alone.
//! - `JAMMY_AUTH=off`: no sign-in, for a Jammy only reachable from places you trust.
//!
//! With none of them set, Jammy stays locked and the login page says how to set a password.

use super::store::Store;
use super::{env_var, jobs::fail, jobs::json_body, jobs::reply, jobs::JsonResponse, random_id, render_slot};
use rocket::data::Data;
use rocket::fairing::{Fairing, Info, Kind};
use rocket::http::uri::Origin;
use rocket::http::{Cookie, CookieJar, Header, Method, RawStr, SameSite, Status};
use rocket::request::{FromRequest, Outcome, Request};
use rocket::response::content::RawHtml;
use rocket::response::{self, Redirect, Responder};
use rocket::State;
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const COOKIE: &str = "jammy_session";
const SESSION_DAYS: i64 = 30;
const MIN_PASSWORD: usize = 12;
/// Failed sign-ins are counted over this window, per client and in total.
const WINDOW: i64 = 15 * 60;
const PER_CLIENT: usize = 5;
const IN_TOTAL: usize = 30;
const FAILED_DELAY: Duration = Duration::from_millis(400);

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

fn sha256_hex(parts: &[&[u8]]) -> String {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update(part);
    }
    hash.finalize().iter().map(|byte| format!("{byte:02x}")).collect()
}

fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0, |diff, (x, y)| diff | (x ^ y)) == 0
}

/// Paths anyone may load. `/internal/*` is not open: its routes check `WORKSPACE_TOKEN` themselves.
fn public(path: &str) -> bool {
    matches!(path, "/login" | "/api/login" | "/api/logout" | "/healthz" | "/auth/denied")
        || path.starts_with("/assets/")
        || path.starts_with("/internal/")
}

/// Sessions: the SHA-256 of each cookie value and when it expires. In SQLite when there is a store, so a restart or
/// an app update does not sign everyone out; in memory otherwise.
struct Sessions {
    store: Option<Arc<Store>>,
    memory: Mutex<HashMap<String, i64>>,
}

impl Sessions {
    fn create(&self, at: i64) -> Result<String, String> {
        let token = format!("{}{}", random_id(), random_id());
        let id = sha256_hex(&[token.as_bytes()]);
        let expires = at + SESSION_DAYS * 86_400;
        if let Some(store) = &self.store {
            let conn = store.conn();
            conn.execute("DELETE FROM sessions WHERE expires <= ?1", params![at]).map_err(|e| e.to_string())?;
            conn.execute("INSERT INTO sessions (id, created, expires) VALUES (?1, ?2, ?3)", params![id, at, expires])
                .map_err(|e| e.to_string())?;
        } else {
            let mut memory = self.memory.lock().unwrap_or_else(|p| p.into_inner());
            memory.retain(|_, until| *until > at);
            memory.insert(id, expires);
        }
        Ok(token)
    }

    fn valid(&self, token: &str, at: i64) -> bool {
        if token.len() != 64 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
            return false;
        }
        let id = sha256_hex(&[token.as_bytes()]);
        let expires = match &self.store {
            Some(store) => store
                .conn()
                .query_row("SELECT expires FROM sessions WHERE id = ?1", params![id], |row| row.get::<_, i64>(0))
                .optional()
                .ok()
                .flatten(),
            None => self.memory.lock().unwrap_or_else(|p| p.into_inner()).get(&id).copied(),
        };
        expires.is_some_and(|until| until > at)
    }

    fn remove(&self, token: &str) {
        let id = sha256_hex(&[token.as_bytes()]);
        match &self.store {
            Some(store) => {
                let _ = store.conn().execute("DELETE FROM sessions WHERE id = ?1", params![id]);
            }
            None => {
                self.memory.lock().unwrap_or_else(|p| p.into_inner()).remove(&id);
            }
        }
    }

    /// Signs every browser out when the password changes (or is removed), so changing it is how to revoke sessions.
    fn forget_if_password_changed(&self, password: Option<&str>) -> Result<(), String> {
        let Some(store) = &self.store else { return Ok(()) };
        let conn = store.conn();
        let fail = |e: rusqlite::Error| format!("can't check the sign-in sessions: {e}");
        let stored: Option<String> =
            conn.query_row("SELECT value FROM settings WHERE key = 'auth_password'", [], |row| row.get(0)).optional().map_err(fail)?;
        let salt = stored.as_deref().and_then(|v| v.split_once(':')).map_or_else(random_id, |(salt, _)| salt.to_string());
        let current = password.map(|p| format!("{salt}:{}", sha256_hex(&[b"jammy-password\0", salt.as_bytes(), b"\0", p.as_bytes()])));
        if stored == current {
            return Ok(());
        }
        conn.execute("DELETE FROM sessions", []).map_err(fail)?;
        match current {
            Some(value) => conn.execute(
                "INSERT INTO settings (key, value) VALUES ('auth_password', ?1) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![value],
            ),
            None => conn.execute("DELETE FROM settings WHERE key = 'auth_password'", []),
        }
        .map_err(fail)?;
        Ok(())
    }
}

/// Failed sign-ins per client and in total over the last [`WINDOW`] seconds.
#[derive(Default)]
struct Limiter {
    clients: HashMap<String, VecDeque<i64>>,
    total: VecDeque<i64>,
}

impl Limiter {
    fn prune(&mut self, at: i64) {
        let old = |list: &mut VecDeque<i64>| {
            while list.front().is_some_and(|t| *t <= at - WINDOW) {
                list.pop_front();
            }
        };
        old(&mut self.total);
        self.clients.retain(|_, list| {
            old(list);
            !list.is_empty()
        });
    }

    /// Seconds until this client may try again, if it is blocked.
    fn wait(&mut self, client: &str, at: i64) -> Option<i64> {
        self.prune(at);
        let blocked = |list: &VecDeque<i64>, limit: usize| (list.len() >= limit).then(|| list[list.len() - limit] + WINDOW - at);
        let mine = self.clients.get(client).and_then(|list| blocked(list, PER_CLIENT));
        let all = blocked(&self.total, IN_TOTAL);
        mine.into_iter().chain(all).max().map(|s| s.max(1))
    }

    fn failed(&mut self, client: &str, at: i64) {
        self.clients.entry(client.to_string()).or_default().push_back(at);
        self.total.push_back(at);
    }

    fn succeeded(&mut self, client: &str) {
        self.clients.remove(client);
    }
}

pub struct Auth {
    password: Option<String>,
    proxy_header: Option<String>,
    off: bool,
    secure_cookie: Option<bool>,
    sessions: Sessions,
    limiter: Mutex<Limiter>,
    login_page: String,
}

impl Auth {
    pub fn from_env(store: Option<Arc<Store>>, login_html: &str) -> Result<Self, String> {
        let off = match env_var("JAMMY_AUTH").map(|v| v.trim().to_ascii_lowercase()) {
            None => false,
            Some(v) if v == "off" => true,
            Some(v) => return Err(format!("JAMMY_AUTH must be empty or off, not {v:?}")),
        };
        let secure_cookie = match env_var("JAMMY_COOKIE_SECURE").map(|v| v.trim().to_ascii_lowercase()) {
            None => None,
            Some(v) if v == "true" => Some(true),
            Some(v) if v == "false" => Some(false),
            Some(v) => return Err(format!("JAMMY_COOKIE_SECURE must be true, false or empty, not {v:?}")),
        };
        Self::new(env_var("JAMMY_PASSWORD"), env_var("JAMMY_AUTH_PROXY_HEADER"), off, secure_cookie, store, login_html)
    }

    fn new(
        password: Option<String>,
        proxy_header: Option<String>,
        off: bool,
        secure_cookie: Option<bool>,
        store: Option<Arc<Store>>,
        login_html: &str,
    ) -> Result<Self, String> {
        if off && (password.is_some() || proxy_header.is_some()) {
            return Err("JAMMY_AUTH=off turns sign-in off, so leave JAMMY_PASSWORD and JAMMY_AUTH_PROXY_HEADER empty".into());
        }
        if let Some(password) = &password {
            if password.chars().count() < MIN_PASSWORD {
                return Err(format!("JAMMY_PASSWORD must be at least {MIN_PASSWORD} characters"));
            }
        }
        if let Some(header) = &proxy_header {
            if header.bytes().any(|b| !(b.is_ascii_alphanumeric() || b == b'-' || b == b'_')) {
                return Err(format!("JAMMY_AUTH_PROXY_HEADER must be a header name, not {header:?}"));
            }
        }
        let sessions = Sessions { store, memory: Mutex::default() };
        sessions.forget_if_password_changed(password.as_deref())?;
        let config = json!({ "password": password.is_some(), "proxy": proxy_header.is_some() });
        let login_page = render_slot(login_html, &config)?;
        Ok(Self { password, proxy_header, off, secure_cookie, sessions, limiter: Mutex::default(), login_page })
    }

    /// Whether the page should offer Sign out.
    pub fn sign_out(&self) -> bool {
        self.password.is_some()
    }

    pub fn describe(&self) -> &'static str {
        match (self.off, &self.password, &self.proxy_header) {
            (true, _, _) => "jammy: JAMMY_AUTH=off, so anyone who can reach this port can use Jammy",
            (_, None, None) => "jammy: no JAMMY_PASSWORD or JAMMY_AUTH_PROXY_HEADER is set, so Jammy stays locked; the login page says how to set one",
            (_, Some(_), None) => "jammy: password sign-in is on",
            (_, None, Some(_)) => "jammy: sign-in is left to the reverse proxy (JAMMY_AUTH_PROXY_HEADER)",
            (_, Some(_), Some(_)) => "jammy: password sign-in is on, and the reverse proxy's header is trusted too",
        }
    }

    fn signed_in(&self, req: &Request<'_>) -> bool {
        if self.off {
            return true;
        }
        if let Some(name) = &self.proxy_header {
            if req.headers().get_one(name).is_some_and(|v| !v.trim().is_empty()) {
                return true;
            }
        }
        self.password.is_some() && req.cookies().get(COOKIE).is_some_and(|c| self.sessions.valid(c.value(), now()))
    }

    fn secure(&self, req: &Request<'_>) -> bool {
        self.secure_cookie
            .unwrap_or_else(|| req.headers().get_one("X-Forwarded-Proto").is_some_and(|p| p.trim().eq_ignore_ascii_case("https")))
    }

    pub fn fairing(self: &Arc<Self>) -> Gate {
        Gate(self.clone())
    }
}

/// A request that changes something must come from Jammy's own page. Browsers say where a request came from in
/// `Sec-Fetch-Site`; requests without it (curl, old browsers) are judged by the cookie's SameSite=Lax alone.
fn cross_site(req: &Request<'_>) -> bool {
    let changes = !matches!(req.method(), Method::Get | Method::Head | Method::Options);
    changes && req.headers().get_one("Sec-Fetch-Site").is_some_and(|site| site != "same-origin" && site != "none")
}

#[derive(Default, Clone)]
struct Denied {
    api: bool,
    cross_site: bool,
    next: String,
}

pub struct Gate(Arc<Auth>);

#[rocket::async_trait]
impl Fairing for Gate {
    fn info(&self) -> Info {
        Info { name: "Sign-in", kind: Kind::Request }
    }

    async fn on_request(&self, req: &mut Request<'_>, _: &mut Data<'_>) {
        let path = req.uri().path().as_str().to_owned();
        let cross = cross_site(req) && !path.starts_with("/internal/");
        if !cross && (public(&path) || self.0.signed_in(req)) {
            return;
        }
        let next = req.uri().to_string();
        let denied = Denied { api: path.starts_with("/api/"), cross_site: cross, next };
        req.local_cache(|| denied.clone());
        req.set_method(Method::Get);
        req.set_uri(Origin::parse("/auth/denied").expect("a valid path"));
    }
}

pub enum Refusal {
    Api(JsonResponse),
    Page(Box<Redirect>),
}

impl<'r> Responder<'r, 'static> for Refusal {
    fn respond_to(self, req: &'r Request<'_>) -> response::Result<'static> {
        match self {
            Self::Api(json) => {
                let login = json.0 == Status::Unauthorized;
                let mut res = json.respond_to(req)?;
                if login {
                    res.set_header(Header::new("X-Jammy-Login", "required"));
                }
                Ok(res)
            }
            Self::Page(redirect) => redirect.respond_to(req),
        }
    }
}

pub struct DeniedRequest(Denied);

#[rocket::async_trait]
impl<'r> FromRequest<'r> for DeniedRequest {
    type Error = ();

    async fn from_request(req: &'r Request<'_>) -> Outcome<Self, ()> {
        Outcome::Success(Self(req.local_cache(Denied::default).clone()))
    }
}

#[get("/auth/denied")]
pub fn denied(request: DeniedRequest) -> Refusal {
    let denied = request.0;
    if denied.cross_site {
        return Refusal::Api(fail(Status::Forbidden, "Jammy only accepts this from its own page."));
    }
    if denied.api {
        return Refusal::Api(fail(Status::Unauthorized, "Sign in to Jammy first."));
    }
    if denied.next.is_empty() || denied.next == "/" {
        return Refusal::Page(Box::new(Redirect::to("/login")));
    }
    Refusal::Page(Box::new(Redirect::to(format!("/login?next={}", RawStr::new(&denied.next).percent_encode()))))
}

pub struct SignedIn(bool);

#[rocket::async_trait]
impl<'r> FromRequest<'r> for SignedIn {
    type Error = ();

    async fn from_request(req: &'r Request<'_>) -> Outcome<Self, ()> {
        let auth = req.rocket().state::<Arc<Auth>>().expect("auth is managed");
        Outcome::Success(Self(auth.signed_in(req)))
    }
}

pub enum LoginPage {
    Page(RawHtml<String>),
    Home(Box<Redirect>),
}

impl<'r> Responder<'r, 'static> for LoginPage {
    fn respond_to(self, req: &'r Request<'_>) -> response::Result<'static> {
        match self {
            Self::Page(html) => {
                let mut res = html.respond_to(req)?;
                res.set_header(Header::new("Cache-Control", "no-store"));
                Ok(res)
            }
            Self::Home(redirect) => redirect.respond_to(req),
        }
    }
}

#[get("/login")]
pub fn login_page(auth: &State<Arc<Auth>>, signed_in: SignedIn) -> LoginPage {
    if signed_in.0 {
        LoginPage::Home(Box::new(Redirect::to("/")))
    } else {
        LoginPage::Page(RawHtml(auth.login_page.clone()))
    }
}

pub struct Client(String);

#[rocket::async_trait]
impl<'r> FromRequest<'r> for Client {
    type Error = ();

    async fn from_request(req: &'r Request<'_>) -> Outcome<Self, ()> {
        Outcome::Success(Self(req.client_ip().map_or_else(|| "unknown".into(), |ip| ip.to_string())))
    }
}

pub struct Secure(bool);

#[rocket::async_trait]
impl<'r> FromRequest<'r> for Secure {
    type Error = ();

    async fn from_request(req: &'r Request<'_>) -> Outcome<Self, ()> {
        let auth = req.rocket().state::<Arc<Auth>>().expect("auth is managed");
        Outcome::Success(Self(auth.secure(req)))
    }
}

fn too_many(seconds: i64) -> JsonResponse {
    let minutes = (seconds + 59) / 60;
    let when = if minutes <= 1 { "a minute".to_string() } else { format!("{minutes} minutes") };
    fail(Status::TooManyRequests, format!("Too many wrong passwords. Try again in {when}."))
}

#[post("/login", data = "<data>")]
pub async fn login(auth: &State<Arc<Auth>>, client: Client, secure: Secure, cookies: &CookieJar<'_>, data: Data<'_>) -> JsonResponse {
    let Some(password) = &auth.password else {
        return fail(Status::NotFound, "Password sign-in is off. Set JAMMY_PASSWORD in .env and restart Jammy.");
    };
    if let Some(seconds) = auth.limiter.lock().unwrap_or_else(|p| p.into_inner()).wait(&client.0, now()) {
        return too_many(seconds);
    }
    let body = match json_body(data).await {
        Ok(body) => body,
        Err(error) => return error,
    };
    let given = body.get("password").and_then(Value::as_str).unwrap_or("");
    let right = same(&sha256_hex(&[given.as_bytes()]), &sha256_hex(&[password.as_bytes()]));
    if !right {
        auth.limiter.lock().unwrap_or_else(|p| p.into_inner()).failed(&client.0, now());
        rocket::tokio::time::sleep(FAILED_DELAY).await;
        return fail(Status::Unauthorized, "That password isn't right.");
    }
    auth.limiter.lock().unwrap_or_else(|p| p.into_inner()).succeeded(&client.0);
    let token = match auth.sessions.create(now()) {
        Ok(token) => token,
        Err(error) => return fail(Status::InternalServerError, format!("Couldn't save the session: {error}")),
    };
    let cookie = Cookie::build((COOKIE, token))
        .path("/")
        .http_only(true)
        .same_site(SameSite::Lax)
        .secure(secure.0)
        .max_age(rocket::time::Duration::days(SESSION_DAYS));
    cookies.add(cookie);
    reply(Status::Ok, json!({ "ok": true }))
}

#[post("/logout")]
pub fn logout(auth: &State<Arc<Auth>>, cookies: &CookieJar<'_>) -> JsonResponse {
    if let Some(cookie) = cookies.get(COOKIE) {
        auth.sessions.remove(cookie.value());
    }
    cookies.remove(Cookie::build(COOKIE).path("/"));
    reply(Status::Ok, json!({ "ok": true }))
}

pub fn routes() -> (Vec<rocket::Route>, Vec<rocket::Route>) {
    (routes![denied, login_page], routes![login, logout])
}

#[cfg(test)]
mod tests;
