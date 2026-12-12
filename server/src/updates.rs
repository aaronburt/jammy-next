//! Settings → App updates and automatic updates, both through the host-side updater (`scripts/jammy-updater.py`).

use super::replies::Replies;
use reqwest::{Method, Url};
use rocket::http::Status;
use rocket::request::{FromRequest, Outcome, Request};
use rocket::response::content::RawJson;
use rocket::State;
use serde_json::{json, Value};
use std::time::Duration;
use rocket::tokio::time::{interval_at, Instant, MissedTickBehavior};

/// How often Jammy asks the updater for a new version when automatic updates are on.
const AUTO_EVERY: Duration = Duration::from_secs(15 * 60);
const STATES: [&str; 8] = ["idle", "pulling", "restarting", "current", "updated", "restored", "edited", "failed"];

#[derive(Clone)]
pub struct Updater {
    endpoint: Url,
    token: String,
    client: reqwest::Client,
    /// Update by itself every [`AUTO_EVERY`] while no reply is running (`JAMMY_AUTO_UPDATE`, on unless `off`).
    pub auto: bool,
}

impl Updater {
    pub fn from_env() -> Result<Option<Self>, &'static str> {
        let read = |name: &str| std::env::var(name).ok().filter(|s| !s.trim().is_empty());
        let (endpoint, token) = match (read("JAMMY_UPDATER_URL"), read("JAMMY_UPDATER_TOKEN")) {
            (None, None) => return Ok(None),
            (Some(endpoint), Some(token)) => (endpoint, token),
            _ => return Err("set both JAMMY_UPDATER_URL and JAMMY_UPDATER_TOKEN to enable app updates"),
        };
        let auto = match read("JAMMY_AUTO_UPDATE").as_deref().map(str::trim) {
            None | Some("on") => true,
            Some("off") => false,
            _ => return Err("JAMMY_AUTO_UPDATE must be on or off"),
        };
        let endpoint = Url::parse(&endpoint)
            .ok()
            .filter(|url| matches!(url.scheme(), "http" | "https") && url.host().is_some())
            .ok_or("JAMMY_UPDATER_URL must be an HTTP or HTTPS URL")?;
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(5))
            .build()
            .map_err(|_| "could not initialize the app updater HTTP client")?;
        Ok(Some(Self { endpoint, token, client, auto }))
    }

    async fn request(&self, method: Method) -> Result<Value, Status> {
        let response = self
            .client
            .request(method, self.endpoint.clone())
            .bearer_auth(&self.token)
            .send()
            .await
            .map_err(|_| Status::BadGateway)?;
        if !response.status().is_success() || !matches!(response.content_length(), Some(1..=4096)) {
            return Err(Status::BadGateway);
        }
        let body = response.bytes().await.map_err(|_| Status::BadGateway)?;
        parse_status(&body).ok_or(Status::BadGateway)
    }
}

/// The updater's answer, checked and cut down to what the page shows: `{state, services, detail}`.
fn parse_status(body: &[u8]) -> Option<Value> {
    let value: Value = serde_json::from_slice(body).ok()?;
    let state = value["state"].as_str().filter(|state| STATES.contains(state))?;
    let services: Vec<&str> = value["services"]
        .as_array()
        .map(|list| {
            list.iter()
                .filter_map(Value::as_str)
                .filter(|name| {
                    (1..=40).contains(&name.len())
                        && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_.".contains(&b))
                })
                .take(20)
                .collect()
        })
        .unwrap_or_default();
    let detail: String = value["detail"].as_str().unwrap_or("").chars().take(300).collect();
    Some(json!({ "state": state, "services": services, "detail": detail }))
}

pub struct UpdateAction {
    anyway: bool,
}

#[rocket::async_trait]
impl<'r> FromRequest<'r> for UpdateAction {
    type Error = ();

    async fn from_request(request: &'r Request<'_>) -> Outcome<Self, ()> {
        let headers = request.headers();
        let same_origin = headers.get_one("Sec-Fetch-Site").is_none_or(|site| site == "same-origin");
        match headers.get_one("X-Jammy-Update") {
            Some(value @ ("1" | "anyway")) if same_origin => Outcome::Success(Self { anyway: value == "anyway" }),
            _ => Outcome::Error((Status::Forbidden, ())),
        }
    }
}

fn updater_of(updater: &State<Option<Updater>>) -> Result<&Updater, Status> {
    updater.inner().as_ref().ok_or(Status::NotFound)
}

#[get("/")]
pub async fn status(updater: &State<Option<Updater>>) -> Result<RawJson<String>, Status> {
    Ok(RawJson(updater_of(updater)?.request(Method::GET).await?.to_string()))
}

/// Starts an update. While replies are running it answers `{state: "busy", replies: n}` instead, because recreating
/// the containers ends them, unless the page sends `X-Jammy-Update: anyway`.
#[post("/")]
pub async fn start(
    action: UpdateAction,
    updater: &State<Option<Updater>>,
    replies: &State<Replies>,
) -> Result<RawJson<String>, Status> {
    let updater = updater_of(updater)?;
    let running = replies.running();
    if running > 0 && !action.anyway {
        return Ok(RawJson(json!({ "state": "busy", "replies": running }).to_string()));
    }
    Ok(RawJson(updater.request(Method::POST).await?.to_string()))
}

/// Asks the updater for a new version every [`AUTO_EVERY`], skipping a turn while any reply or job is running.
pub fn run_auto(updater: Updater, replies: Replies) {
    if !updater.auto {
        println!("jammy: JAMMY_AUTO_UPDATE is off, so Jammy updates only from Settings");
        return;
    }
    rocket::tokio::spawn(async move {
        let mut ticks = interval_at(Instant::now() + AUTO_EVERY, AUTO_EVERY);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            ticks.tick().await;
            if replies.running() > 0 {
                continue;
            }
            if let Err(status) = updater.request(Method::POST).await {
                eprintln!("jammy: automatic update check could not reach the updater ({status})");
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_updaters_answer_is_checked_before_the_page_sees_it() {
        let ok = parse_status(br#"{"state":"updated","services":["jammy","workspace","Bad Name","<b>"],"detail":"","x":1}"#).unwrap();
        assert_eq!(ok, json!({ "state": "updated", "services": ["jammy", "workspace"], "detail": "" }));
        let long = format!(r#"{{"state":"edited","detail":"{}"}}"#, "a".repeat(500));
        assert_eq!(parse_status(long.as_bytes()).unwrap()["detail"].as_str().unwrap().len(), 300);
        assert!(parse_status(br#"{"state":"hacked"}"#).is_none());
        assert!(parse_status(b"updated").is_none());
    }
}
