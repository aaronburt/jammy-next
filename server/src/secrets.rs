//! Secrets: values the agent's scripts can use without the agent ever reading them (docs/secrets.md).
//!
//! The workspace's shell has sudo, so anything the workspace is given can be read by the agent. Secrets therefore stay
//! here, in the server's database. The workspace gets only their names and notes. The agent's `run_with_secrets` tool
//! sends a bash script and the names it needs to this server (`POST /internal/secrets/run`, with the workspace's
//! token), and the server:
//!
//! - runs it only if the user trusts that exact script with those secrets, or approved this one run on a card: the
//!   server saw the card go out in the reply and the user's answer come back, so a shell that skips the sidecar's own
//!   check can't run anything unapproved;
//! - has the `runner` container run it, with the secrets as environment variables. The runner is on its own network
//!   with this server, so the workspace can't reach it;
//! - replaces every secret's value (and its base64, hex and URL-encoded forms) in the output with `[hidden]`.
//!
//! The agent writes the script, so the scrubbing alone can't stop a script built to leak a value (printing it
//! backwards, say). Reading the script before approving it is what does; see the docs.
use super::jobs::{fail, json_body, reply, Access, JsonResponse};
use super::store::Store;
use super::env_var;
use rocket::data::Data;
use rocket::http::Status;
use rocket::State;
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const MAX_SECRETS: i64 = 100;
const MAX_VALUE: usize = 16 * 1024;
const MAX_SCRIPT: usize = 32 * 1024;
const MAX_TIMEOUT: u64 = 600;
/// Trusted scripts listed to the agent with each reply, newest first.
const LISTED_SCRIPTS: usize = 20;
/// How long an approved run may wait to be made, how long an unanswered card is remembered (a scheduled job's card
/// waits 12 hours), and how many are remembered at once.
const GRANT_SECONDS: u64 = 15 * 60;
const CARD_SECONDS: u64 = 13 * 3600;
const MAX_GRANTS: usize = 500;
pub const HIDDEN: &str = "[hidden]";
/// Names the runner sets itself, or that would change how bash or the loader behave.
const RESERVED: [&str; 11] = ["PATH", "HOME", "USER", "SHELL", "PWD", "LANG", "TZ", "IFS", "ENV", "TMPDIR", "OUT_DIR"];

fn valid_name(name: &str) -> bool {
    name.len() <= 64
        && name.starts_with(|c: char| c.is_ascii_uppercase() || c == '_')
        && name.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        && !RESERVED.contains(&name)
        && !name.starts_with("LD_")
        && !name.starts_with("BASH")
        && !name.starts_with("JAMMY_")
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// What the user approves: this script with these secrets. The same script with another secret is another approval.
pub fn script_hash(script: &str, names: &[String]) -> String {
    let mut sorted = names.to_vec();
    sorted.sort();
    let mut hash = Sha256::new();
    hash.update(script.as_bytes());
    for name in sorted {
        hash.update([0]);
        hash.update(name.as_bytes());
    }
    hash.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn base64(bytes: &[u8], alphabet: &[u8; 64], pad: bool) -> String {
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, b)| n | (*b as u32) << (16 - 8 * i));
        for i in 0..=chunk.len() {
            out.push(alphabet[(n >> (18 - 6 * i) & 63) as usize] as char);
        }
        if pad {
            out.push_str(&"=".repeat(3 - chunk.len()));
        }
    }
    out
}

const STANDARD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const URL_SAFE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// Every form of the values that would give one away in output, longest first: the value, each long line or word of
/// it, its base64, hex and URL-encoded forms, and for a URL its host.
pub fn variants(values: &[&str]) -> Vec<String> {
    let mut found: Vec<String> = vec![];
    let mut add = |text: &str| {
        if text.len() >= 4 && !found.iter().any(|f| f == text) {
            found.push(text.to_owned());
        }
    };
    for value in values {
        let mut forms: Vec<String> = vec![value.to_string(), value.trim().to_owned()];
        forms.extend(value.lines().map(str::trim).filter(|l| l.len() >= 8).map(str::to_owned));
        // `Bearer <token>`, `user:pass` and the like: the long parts on their own too.
        forms.extend(value.split(|c: char| c.is_whitespace() || c == ':' || c == '@').filter(|w| w.len() >= 8).map(str::to_owned));
        if let Ok(url) = reqwest::Url::parse(value.trim()) {
            forms.push(value.trim().trim_end_matches('/').to_owned());
            if let Some(host) = url.host_str().filter(|_| url.scheme() != "data") {
                if let Some(port) = url.port() {
                    forms.push(format!("{host}:{port}"));
                }
                forms.push(host.to_owned());
            }
        }
        for form in forms {
            add(&form);
            let bytes = form.as_bytes();
            add(&base64(bytes, STANDARD, true));
            add(&base64(bytes, STANDARD, false));
            add(&base64(bytes, URL_SAFE, false));
            add(&bytes.iter().map(|b| format!("{b:02x}")).collect::<String>());
            add(&bytes.iter().map(|b| format!("{b:02X}")).collect::<String>());
            let encoded: String = bytes
                .iter()
                .map(|&b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
                .collect();
            add(&encoded);
        }
    }
    found.sort_by_key(|s| std::cmp::Reverse(s.len()));
    found
}

fn unbase64(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let (mut buffer, mut bits) = (0u32, 0u32);
    for byte in text.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            _ => return None,
        };
        buffer = buffer << 6 | value as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// Replaces every one of `secrets` in a file's bytes with `[hidden]`, text or not.
fn scrub_bytes(data: &[u8], secrets: &[String]) -> Vec<u8> {
    let mut out = data.to_vec();
    for secret in secrets.iter().map(String::as_bytes) {
        if out.len() < secret.len() || !out.windows(secret.len()).any(|w| w == secret) {
            continue;
        }
        let mut next = Vec::with_capacity(out.len());
        let mut i = 0;
        while i < out.len() {
            if out[i..].starts_with(secret) {
                next.extend_from_slice(HIDDEN.as_bytes());
                i += secret.len();
            } else {
                next.push(out[i]);
                i += 1;
            }
        }
        out = next;
    }
    out
}

/// Replaces every one of `secrets` in `text` with `[hidden]`.
pub fn scrub(text: &str, secrets: &[String]) -> String {
    let mut out = text.to_owned();
    for secret in secrets {
        if out.contains(secret.as_str()) {
            out = out.replace(secret.as_str(), HIDDEN);
        }
    }
    out
}

/// An approval card for a run that the server saw go out, and whether the user approved it.
struct Grant {
    hash: String,
    script: String,
    names: Vec<String>,
    name: String,
    approved: bool,
    at: Instant,
}

struct Runner {
    url: String,
    token: String,
}

#[derive(Clone)]
pub struct Secrets {
    store: Option<Arc<Store>>,
    grants: Arc<Mutex<HashMap<String, Grant>>>,
    runner: Option<Arc<Runner>>,
    client: reqwest::Client,
}

impl Default for Secrets {
    fn default() -> Self {
        Self::with_runner(None, None)
    }
}

/// `{script, secrets: [names], name?}` from a card's args or a run request.
fn read_call(body: &Value) -> Result<(String, Vec<String>, String), String> {
    let script = body["script"].as_str().unwrap_or_default();
    if script.trim().is_empty() || script.len() > MAX_SCRIPT || script.contains('\0') {
        return Err(format!("The script must be bash of at most {MAX_SCRIPT} bytes."));
    }
    let names = match &body["secrets"] {
        Value::Array(list) if list.len() <= 32 => {
            let mut names = vec![];
            for item in list {
                let name = item.as_str().filter(|n| valid_name(n)).ok_or("Each secret must be a saved secret's name.")?;
                if !names.iter().any(|n| n == name) {
                    names.push(name.to_owned());
                }
            }
            names
        }
        Value::Null => vec![],
        _ => return Err("secrets must be a list of at most 32 names.".into()),
    };
    let name: String = body["name"].as_str().unwrap_or_default().split_whitespace().collect::<Vec<_>>().join(" ").chars().take(80).collect();
    Ok((script.to_owned(), names, name))
}

impl Secrets {
    pub fn new(store: Option<Arc<Store>>) -> Self {
        let runner = env_var("RUNNER_URL").zip(env_var("RUNNER_TOKEN")).map(|(url, token)| Runner { url: url.trim_end_matches('/').to_owned(), token });
        Self::with_runner(store, runner)
    }

    fn with_runner(store: Option<Arc<Store>>, runner: Option<Runner>) -> Self {
        let client = reqwest::Client::builder().connect_timeout(Duration::from_secs(10)).build().expect("a plain HTTP client always builds");
        Self { store, grants: Arc::default(), runner: runner.map(Arc::new), client }
    }

    #[cfg(test)]
    pub fn for_test(store: Arc<Store>, runner_url: Option<&str>) -> Self {
        Self::with_runner(Some(store), runner_url.map(|url| Runner { url: url.to_owned(), token: "runner-token".into() }))
    }

    fn store(&self) -> Result<&Store, JsonResponse> {
        self.store.as_deref().ok_or_else(|| {
            fail(Status::ServiceUnavailable, "Secrets are saved in Jammy's database. Set JAMMY_DATA_DIR (the Docker image does) and restart.")
        })
    }

    fn names(&self) -> rusqlite::Result<Vec<(String, String, i64)>> {
        let Some(store) = &self.store else { return Ok(vec![]) };
        let conn = store.conn();
        let mut statement = conn.prepare("SELECT name, note, updated FROM secrets ORDER BY name")?;
        let rows = statement.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        rows.collect()
    }

    fn scripts(&self, limit: usize) -> rusqlite::Result<Vec<Value>> {
        let Some(store) = &self.store else { return Ok(vec![]) };
        let conn = store.conn();
        let mut statement = conn.prepare(&format!(
            "SELECT hash, name, script, secrets, created, last_run FROM trusted_scripts ORDER BY COALESCE(last_run, created) DESC LIMIT {limit}"
        ))?;
        let rows = statement.query_map([], |r| {
            Ok(json!({
                "hash": r.get::<_, String>(0)?, "name": r.get::<_, String>(1)?, "script": r.get::<_, String>(2)?,
                "secrets": serde_json::from_str::<Value>(&r.get::<_, String>(3)?).unwrap_or(json!([])),
                "created": r.get::<_, i64>(4)?, "last_run": r.get::<_, Option<i64>>(5)?,
            }))
        })?;
        rows.collect()
    }

    fn values(&self, names: &[String]) -> Result<Vec<(String, String)>, JsonResponse> {
        let store = self.store()?;
        let conn = store.conn();
        let mut out = vec![];
        for name in names {
            let value: Option<String> = conn.query_row("SELECT value FROM secrets WHERE name = ?1", [name], |r| r.get(0)).optional().map_err(broken)?;
            let value = value.ok_or_else(|| fail(Status::BadRequest, format!("There is no secret named {name}. The saved ones are listed in your instructions.")))?;
            out.push((name.clone(), value));
        }
        Ok(out)
    }

    fn trust(&self, hash: &str, script: &str, names: &[String], name: &str) {
        if let Some(store) = &self.store {
            let _ = store.conn().execute(
                "INSERT OR IGNORE INTO trusted_scripts (hash, name, script, secrets, created) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![hash, name, script, json!(names).to_string(), now()],
            );
        }
    }

    fn trusted(&self, hash: &str) -> Result<bool, JsonResponse> {
        let store = self.store()?;
        let conn = store.conn();
        let found = conn.execute("UPDATE trusted_scripts SET last_run = ?2 WHERE hash = ?1", params![hash, now()]).map_err(broken)?;
        Ok(found > 0)
    }

    /// The request body for the workspace: the secrets' names and notes, and the trusted scripts, never a value. Any
    /// `secrets` or `trusted_scripts` the page sent are dropped.
    pub fn apply(&self, body: Vec<u8>) -> Vec<u8> {
        let names = self.names().unwrap_or_default();
        let scripts = self.scripts(LISTED_SCRIPTS).unwrap_or_default();
        let Ok(Value::Object(mut object)) = serde_json::from_slice::<Value>(&body) else {
            return body;
        };
        if names.is_empty() && !object.contains_key("secrets") && !object.contains_key("trusted_scripts") {
            return body;
        }
        object.remove("secrets");
        object.remove("trusted_scripts");
        if !names.is_empty() {
            object.insert("secrets".into(), json!(names.iter().map(|(name, note, _)| json!({ "name": name, "note": note })).collect::<Vec<_>>()));
            let scripts: Vec<Value> =
                scripts.into_iter().map(|s| json!({ "name": s["name"], "script": s["script"], "secrets": s["secrets"] })).collect();
            if !scripts.is_empty() {
                object.insert("trusted_scripts".into(), Value::Array(scripts));
            }
        }
        serde_json::to_vec(&Value::Object(object)).unwrap_or(body)
    }

    /// Follows an `approval` event from the workspace (`data: {...}`): a card for a run is remembered with the exact
    /// script and secrets it shows, until the user answers it.
    pub fn note_card(&self, payload: &str) {
        let Some(data) = payload.strip_prefix("data: ").and_then(|d| serde_json::from_str::<Value>(d).ok()) else { return };
        let (Some(id), Some("run_with_secrets")) = (data["id"].as_str(), data["tool"].as_str()) else { return };
        let Ok((script, names, name)) = read_call(&data["args"]) else { return };
        let hash = script_hash(&script, &names);
        let mut grants = self.grants.lock().unwrap();
        grants.retain(|_, grant| grant.at.elapsed() < Duration::from_secs(CARD_SECONDS));
        if grants.len() < MAX_GRANTS {
            grants.insert(id.to_owned(), Grant { hash, script, names, name, approved: false, at: Instant::now() });
        }
    }

    /// Follows the user's answer to a card (`{"id", "choice"}`) as it is passed to the workspace. `always` also trusts
    /// that script with those secrets from now on.
    pub fn note_answer(&self, body: &[u8]) {
        let Ok(answer) = serde_json::from_slice::<Value>(body) else { return };
        let Some(id) = answer["id"].as_str() else { return };
        let mut grants = self.grants.lock().unwrap();
        match answer["choice"].as_str() {
            Some(choice @ ("once" | "always")) => {
                if let Some(grant) = grants.get_mut(id) {
                    grant.approved = true;
                    grant.at = Instant::now();
                    if choice == "always" {
                        self.trust(&grant.hash, &grant.script, &grant.names, &grant.name);
                    }
                }
            }
            _ => {
                grants.remove(id);
            }
        }
    }

    /// Drops the card an answer was for, when the answer didn't reach the workspace.
    pub fn forget(&self, body: &[u8]) {
        if let Some(id) = serde_json::from_slice::<Value>(body).ok().and_then(|a| a["id"].as_str().map(str::to_owned)) {
            self.grants.lock().unwrap().remove(&id);
        }
    }

    /// Uses up an approval for exactly this script and these secrets. False when there is none.
    fn take_grant(&self, id: &str, hash: &str) -> bool {
        let mut grants = self.grants.lock().unwrap();
        let ok = grants.get(id).is_some_and(|g| g.approved && g.at.elapsed() < Duration::from_secs(GRANT_SECONDS) && g.hash == hash);
        if ok {
            grants.remove(id);
        }
        ok
    }

    /// Runs the script in the runner container and returns what the agent sees, with every secret hidden.
    async fn execute(&self, script: &str, values: &[(String, String)], stdin: &str, timeout: u64) -> Result<Value, String> {
        let runner = self.runner.as_ref().ok_or("The runner container isn't set up, so scripts with secrets can't run. Set RUNNER_TOKEN in .env and run docker compose up -d (docs/secrets.md).")?;
        let hidden = variants(&values.iter().map(|(_, v)| v.as_str()).collect::<Vec<_>>());
        let env: serde_json::Map<String, Value> = values.iter().map(|(k, v)| (k.clone(), Value::String(v.clone()))).collect();
        let response = self
            .client
            .post(format!("{}/run", runner.url))
            .bearer_auth(&runner.token)
            .timeout(Duration::from_secs(timeout + 20))
            .header("Content-Type", "application/json")
            .body(json!({ "script": script, "env": env, "stdin": stdin, "timeout": timeout }).to_string())
            .send()
            .await
            .map_err(|e| format!("Jammy can't reach the runner container: {}", e.without_url()))?;
        let status = response.status();
        let text = response.text().await.map_err(|e| format!("The runner's answer broke off: {}", e.without_url()))?;
        let result: Value = serde_json::from_str(&text).map_err(|_| format!("The runner answered HTTP {status} with something that isn't JSON."))?;
        if !status.is_success() {
            return Err(scrub(result["error"].as_str().unwrap_or("The runner refused the script."), &hidden));
        }
        // Files the script left in $OUT_DIR, with the secrets hidden in their bytes too.
        let files: Vec<Value> = result["files"]
            .as_array()
            .map(|files| {
                files
                    .iter()
                    .filter_map(|file| {
                        let data = scrub_bytes(&unbase64(file["data"].as_str()?)?, &hidden);
                        Some(json!({ "name": file["name"].as_str()?, "size": data.len(), "data": base64(&data, STANDARD, true) }))
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(json!({
            "files": files,
            "skipped": result["skipped"].as_array().cloned().unwrap_or_default(),
            "exit": result["exit"],
            "timed_out": result["timed_out"].as_bool().unwrap_or(false),
            "truncated": result["truncated"].as_bool().unwrap_or(false),
            "output": scrub(result["output"].as_str().unwrap_or_default(), &hidden),
        }))
    }
}

fn broken(error: impl std::fmt::Display) -> JsonResponse {
    fail(Status::InternalServerError, format!("The secrets list failed: {error}"))
}

fn text_field(body: &Value, key: &str, max: usize) -> Result<Option<String>, JsonResponse> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.len() <= max && !s.contains('\0') => Ok(Some(s.clone())),
        Some(_) => Err(fail(Status::BadRequest, format!("{key} must be text of at most {max} bytes."))),
    }
}

#[get("/")]
pub fn list(secrets: &State<Secrets>) -> JsonResponse {
    let result = || {
        let names = secrets.names().map_err(broken)?;
        let scripts = secrets.scripts(200).map_err(broken)?;
        Ok(reply(Status::Ok, json!({
            "secrets": names.iter().map(|(name, note, updated)| json!({ "name": name, "note": note, "set": true, "updated": updated })).collect::<Vec<_>>(),
            "scripts": scripts,
            "runner": secrets.runner.is_some(),
            "can_save": secrets.store.is_some(),
        })))
    };
    result().unwrap_or_else(|e: JsonResponse| e)
}

#[post("/", data = "<data>")]
pub async fn create(data: Data<'_>, secrets: &State<Secrets>) -> JsonResponse {
    let result = async {
        let store = secrets.store()?;
        let body = json_body(data).await?;
        let name = body["name"].as_str().unwrap_or_default().trim().to_owned();
        if !valid_name(&name) {
            return Err(fail(Status::BadRequest, "Name it like an environment variable: capital letters, digits and _, such as HA_TOKEN. PATH, HOME and names starting LD_, BASH or JAMMY_ are taken."));
        }
        let value = text_field(&body, "value", MAX_VALUE)?.filter(|v| !v.is_empty()).ok_or_else(|| fail(Status::BadRequest, "Enter the secret's value."))?;
        let note = text_field(&body, "note", 500)?.unwrap_or_default().trim().to_owned();
        let conn = store.conn();
        let count: i64 = conn.query_row("SELECT COUNT(*) FROM secrets", [], |r| r.get(0)).map_err(broken)?;
        if count >= MAX_SECRETS {
            return Err(fail(Status::Conflict, format!("Jammy keeps at most {MAX_SECRETS} secrets.")));
        }
        let added = conn
            .execute("INSERT OR IGNORE INTO secrets (name, value, note, created, updated) VALUES (?1, ?2, ?3, ?4, ?4)", params![name, value, note, now()])
            .map_err(broken)?;
        if added == 0 {
            return Err(fail(Status::Conflict, format!("{name} is already saved. Edit it to change its value.")));
        }
        Ok(reply(Status::Created, json!({ "name": name, "note": note, "set": true })))
    };
    result.await.unwrap_or_else(|e: JsonResponse| e)
}

/// `{value?, note?}`: a missing or empty value keeps the saved one.
#[patch("/<name>", data = "<data>")]
pub async fn update(name: &str, data: Data<'_>, secrets: &State<Secrets>) -> JsonResponse {
    let result = async {
        let store = secrets.store()?;
        let body = json_body(data).await?;
        let value = text_field(&body, "value", MAX_VALUE)?.filter(|v| !v.is_empty());
        let note = text_field(&body, "note", 500)?.map(|n| n.trim().to_owned());
        let conn = store.conn();
        let changed = conn
            .execute(
                "UPDATE secrets SET value = COALESCE(?2, value), note = COALESCE(?3, note), updated = ?4 WHERE name = ?1",
                params![name, value, note, now()],
            )
            .map_err(broken)?;
        if changed == 0 {
            return Err(fail(Status::NotFound, "No such secret."));
        }
        Ok(reply(Status::Ok, json!({ "name": name, "set": true })))
    };
    result.await.unwrap_or_else(|e: JsonResponse| e)
}

#[delete("/<name>")]
pub fn remove(name: &str, secrets: &State<Secrets>) -> JsonResponse {
    let result = || {
        let gone = secrets.store()?.conn().execute("DELETE FROM secrets WHERE name = ?1", [name]).map_err(broken)?;
        if gone == 0 {
            return Err(fail(Status::NotFound, "No such secret."));
        }
        Ok(reply(Status::Ok, json!({ "deleted": name })))
    };
    result().unwrap_or_else(|e: JsonResponse| e)
}

/// Stops trusting a script: its next run asks again.
#[delete("/scripts/<hash>")]
pub fn forget_script(hash: &str, secrets: &State<Secrets>) -> JsonResponse {
    let result = || {
        let gone = secrets.store()?.conn().execute("DELETE FROM trusted_scripts WHERE hash = ?1", [hash]).map_err(broken)?;
        if gone == 0 {
            return Err(fail(Status::NotFound, "No such script."));
        }
        Ok(reply(Status::Ok, json!({ "deleted": hash })))
    };
    result().unwrap_or_else(|e: JsonResponse| e)
}

/// The agent's run, from the workspace: `{script, secrets, name?, stdin?, timeout?, approval?}`. Without a trusted
/// script or an approved card it answers 403 with `"approval": true`, and the workspace asks the user and tries again.
#[post("/run", data = "<data>")]
pub async fn run(_access: Access, data: Data<'_>, secrets: &State<Secrets>) -> JsonResponse {
    let result = async {
        let body = json_body(data).await?;
        let (script, names, _) = read_call(&body).map_err(|e| fail(Status::BadRequest, e))?;
        let values = secrets.values(&names)?;
        let stdin = text_field(&body, "stdin", 16 * 1024)?.unwrap_or_default();
        let timeout = body["timeout"].as_u64().unwrap_or(60).clamp(1, MAX_TIMEOUT);
        let hash = script_hash(&script, &names);
        let approved = match body["approval"].as_str() {
            Some(id) => secrets.take_grant(id, &hash),
            None => false,
        };
        if !approved && !secrets.trusted(&hash)? {
            return Err(reply(
                Status::Forbidden,
                json!({ "error": "This script isn't trusted with these secrets, so it needs the user's approval on a card first.", "approval": true }),
            ));
        }
        let outcome = secrets.execute(&script, &values, &stdin, timeout).await.map_err(|e| fail(Status::BadGateway, e))?;
        Ok(reply(Status::Ok, outcome))
    };
    result.await.unwrap_or_else(|e: JsonResponse| e)
}

#[cfg(test)]
mod tests;
