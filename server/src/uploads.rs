//! Files attached in the composer that are too large to send inline. Each is saved as `<dir>/<key>/<name>`, which the
//! workspace sees read-only under `/uploads`, and its chat message keeps a ref `{kind: "upload", key, path}`.
//!
//! Files are cleaned up two ways: the Files tab lists them, with the chats that mention each, and deletes one on
//! request; and a sweep deletes a file no stored chat mentions once it is older than `JAMMY_UPLOAD_KEEP_DAYS`. A file a
//! chat still mentions is never deleted by the sweep.

use rocket::data::{Data, ToByteUnit};
use rocket::http::Status;
use rocket::response::content::RawJson;
use rocket::tokio::fs;
use rocket::State;
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::store::Store;
use super::{env_var, valid_token, Config};

const DEFAULT_LIMIT_MIB: u64 = 512;
const DEFAULT_KEEP_DAYS: u64 = 7;
const DAY_MS: i64 = 24 * 3600 * 1000;
/// A folder that still holds only `.partial` this long after it was made is an upload that never finished.
const PARTIAL_MS: i64 = DAY_MS;
const SWEEP_EVERY: Duration = Duration::from_secs(3600);
/// When this server first looked after uploads. Files are only swept a full keep period after it, so a browser that
/// still has chats to move to the server (from before chats were stored there) has time to do so.
const WATCH_SINCE: &str = "uploads_watch_since";

pub struct Uploads {
    dir: PathBuf,
    workspace_dir: String,
    pub limit: u64,
    /// How long a file no chat mentions is kept, in days. `0` keeps every file until it is deleted by hand.
    keep_days: u64,
    /// The chats, to see which files they mention. Without it nothing is swept but unfinished uploads.
    store: Option<Arc<Store>>,
}

impl Uploads {
    pub fn from_env(store: Option<Arc<Store>>) -> Result<Option<Self>, String> {
        let Some(dir) = env_var("JAMMY_UPLOADS_DIR") else { return Ok(None) };
        if !std::path::Path::new(&dir).is_dir() {
            return Err(format!("JAMMY_UPLOADS_DIR {dir} is not a folder"));
        }
        let limit = match env_var("JAMMY_UPLOAD_LIMIT_MIB") {
            None => DEFAULT_LIMIT_MIB,
            Some(v) => v
                .trim()
                .parse::<u64>()
                .ok()
                .filter(|n| (1..=1024 * 1024).contains(n))
                .ok_or_else(|| format!("JAMMY_UPLOAD_LIMIT_MIB must be a whole number of MiB, not {v:?}"))?,
        };
        let keep_days = match env_var("JAMMY_UPLOAD_KEEP_DAYS") {
            None => DEFAULT_KEEP_DAYS,
            Some(v) => v
                .trim()
                .parse::<u64>()
                .ok()
                .filter(|n| *n <= 36500)
                .ok_or_else(|| format!("JAMMY_UPLOAD_KEEP_DAYS must be a whole number of days (0 keeps files forever), not {v:?}"))?,
        };
        let workspace_dir = env_var("JAMMY_WORKSPACE_UPLOADS_DIR").unwrap_or_else(|| dir.clone());
        Ok(Some(Self {
            dir: dir.into(),
            workspace_dir: workspace_dir.trim_end_matches('/').to_owned(),
            limit: limit * 1024 * 1024,
            keep_days,
            store,
        }))
    }

    fn keep_ms(&self) -> Option<i64> {
        (self.keep_days > 0).then(|| self.keep_days as i64 * DAY_MS)
    }
}

fn millis(time: SystemTime) -> i64 {
    time.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

fn now_ms() -> i64 {
    millis(SystemTime::now())
}

/// One upload folder.
#[derive(Debug, PartialEq)]
struct Entry {
    key: String,
    /// The file's name, or `None` while (or if) it is still `.partial`.
    name: Option<String>,
    size: u64,
    /// When the folder last changed: when the upload finished, or when a draft last said it still needs it.
    modified: i64,
}

fn scan(dir: &Path) -> std::io::Result<Vec<Entry>> {
    let mut entries = Vec::new();
    for folder in std::fs::read_dir(dir)? {
        let folder = folder?;
        let key = folder.file_name().to_string_lossy().into_owned();
        if !valid_token(&key) || !folder.file_type()?.is_dir() {
            continue;
        }
        let modified = folder.metadata()?.modified().map_or(0, millis);
        let mut entry = Entry { key, name: None, size: 0, modified };
        for file in std::fs::read_dir(folder.path())? {
            let file = file?;
            let name = file.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || !file.file_type()?.is_file() {
                continue;
            }
            entry.size = file.metadata()?.len();
            entry.name = Some(name);
            break;
        }
        entries.push(entry);
    }
    entries.sort_by(|a, b| b.modified.cmp(&a.modified).then_with(|| a.key.cmp(&b.key)));
    Ok(entries)
}

/// The chats (id and title) whose messages mention each upload key.
fn mentions(conn: &Connection) -> rusqlite::Result<HashMap<String, Vec<(String, String)>>> {
    let mut statement = conn.prepare(
        "SELECT DISTINCT json_extract(ref.value, '$.key'), chats.id, chats.title, chats.updated
         FROM messages JOIN chats ON chats.id = messages.chat_id, json_each(messages.refs) AS ref
         WHERE messages.refs IS NOT NULL AND json_valid(messages.refs) AND json_extract(ref.value, '$.key') IS NOT NULL
         ORDER BY chats.updated DESC",
    )?;
    let mut found: HashMap<String, Vec<(String, String)>> = HashMap::new();
    let rows = statement.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?;
    for row in rows {
        let (key, id, title) = row?;
        let chats = found.entry(key).or_default();
        if !chats.iter().any(|(seen, _)| *seen == id) {
            chats.push((id, title));
        }
    }
    Ok(found)
}

/// When this server started looking after uploads, recording now if it never has.
fn watch_since(conn: &Connection, now: i64) -> rusqlite::Result<i64> {
    let stored: Option<String> = conn.query_row("SELECT value FROM settings WHERE key = ?1", [WATCH_SINCE], |r| r.get(0)).optional()?;
    if let Some(since) = stored.and_then(|v| v.parse().ok()) {
        return Ok(since);
    }
    conn.execute("INSERT OR REPLACE INTO settings (key, value) VALUES (?1, ?2)", rusqlite::params![WATCH_SINCE, now.to_string()])?;
    Ok(now)
}

/// The keys to delete: unfinished uploads a day old, and finished files no chat mentions that are older than the keep
/// period. `mentioned` is `None` when the chats can't be read, and then only unfinished uploads go.
fn expired<'a>(entries: &'a [Entry], mentioned: Option<&HashMap<String, Vec<(String, String)>>>, keep_ms: Option<i64>, since: i64, now: i64) -> Vec<&'a str> {
    let sweep_files = match (mentioned, keep_ms) {
        (Some(mentioned), Some(keep)) if since <= now - keep => Some((mentioned, now - keep)),
        _ => None,
    };
    entries
        .iter()
        .filter(|e| match (&e.name, sweep_files) {
            (None, _) => e.modified < now - PARTIAL_MS,
            (Some(_), Some((mentioned, cutoff))) => e.modified < cutoff && !mentioned.contains_key(&e.key),
            (Some(_), None) => false,
        })
        .map(|e| e.key.as_str())
        .collect()
}

/// Delete what has expired, returning how many folders went.
fn sweep(uploads: &Uploads, now: i64) -> Result<usize, String> {
    let entries = scan(&uploads.dir).map_err(|e| format!("can't read {}: {e}", uploads.dir.display()))?;
    let (mentioned, since) = match &uploads.store {
        Some(store) => {
            let conn = store.conn();
            (Some(mentions(&conn).map_err(|e| e.to_string())?), watch_since(&conn, now).map_err(|e| e.to_string())?)
        }
        None => (None, now),
    };
    let mut removed = 0;
    for key in expired(&entries, mentioned.as_ref(), uploads.keep_ms(), since, now) {
        match std::fs::remove_dir_all(uploads.dir.join(key)) {
            Ok(()) => removed += 1,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => eprintln!("jammy: can't delete the upload {key}: {e}"),
        }
    }
    Ok(removed)
}

/// Sweep now and then every hour.
pub fn run_sweeper(uploads: Arc<Uploads>) {
    rocket::tokio::spawn(async move {
        let mut ticks = rocket::tokio::time::interval(SWEEP_EVERY);
        loop {
            ticks.tick().await;
            let uploads = uploads.clone();
            match rocket::tokio::task::spawn_blocking(move || sweep(&uploads, now_ms())).await {
                Ok(Ok(0)) => {}
                Ok(Ok(n)) => println!("jammy: deleted {n} uploaded file{} no chat mentions", if n == 1 { "" } else { "s" }),
                Ok(Err(e)) => eprintln!("jammy: can't clean up uploads: {e}"),
                Err(_) => {}
            }
        }
    });
}

fn safe_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| if c.is_control() || matches!(c, '/' | '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*') { '_' } else { c })
        .collect();
    let mut cleaned = cleaned.trim().trim_start_matches('.').trim_end_matches([' ', '.']).to_owned();
    while cleaned.len() > 200 {
        cleaned.pop();
    }
    if cleaned.is_empty() { "file".into() } else { cleaned }
}

/// Every upload, newest first, with the chats that mention it and when the sweep will delete it.
#[get("/")]
pub async fn list(cfg: &State<Config>) -> Result<RawJson<String>, Status> {
    let uploads: Arc<Uploads> = cfg.uploads.clone().ok_or(Status::NotFound)?;
    let body = rocket::tokio::task::spawn_blocking(move || listing(&uploads, now_ms())).await.map_err(|_| Status::InternalServerError)?;
    body.map(|v| RawJson(v.to_string())).map_err(|e| {
        eprintln!("jammy: can't list uploads: {e}");
        Status::InternalServerError
    })
}

fn listing(uploads: &Uploads, now: i64) -> Result<Value, String> {
    let entries = scan(&uploads.dir).map_err(|e| e.to_string())?;
    let (mentioned, since) = match &uploads.store {
        Some(store) => {
            let conn = store.conn();
            (Some(mentions(&conn).map_err(|e| e.to_string())?), Some(watch_since(&conn, now).map_err(|e| e.to_string())?))
        }
        None => (None, None),
    };
    let keep = uploads.keep_ms();
    let files: Vec<Value> = entries
        .iter()
        .filter_map(|e| {
            let name = e.name.as_ref()?;
            let chats = mentioned.as_ref().map(|m| {
                m.get(&e.key).map_or_else(Vec::new, |chats| chats.iter().map(|(id, title)| json!({ "id": id, "title": title })).collect())
            });
            // A file no chat mentions goes at the first sweep after both it and the watch are a keep period old.
            let expires = match (&chats, keep, since) {
                (Some(chats), Some(keep), Some(since)) if chats.is_empty() => Some(e.modified.max(since) + keep),
                _ => None,
            };
            Some(json!({
                "key": e.key,
                "name": name,
                "path": format!("{}/{}/{name}", uploads.workspace_dir, e.key),
                "size": e.size,
                "modified": e.modified,
                "chats": chats,
                "expires": expires,
            }))
        })
        .collect();
    let total: u64 = entries.iter().map(|e| e.size).sum();
    Ok(json!({ "files": files, "total": total, "keep_days": uploads.keep_days, "checks_chats": mentioned.is_some() }))
}

/// A draft that still holds this file says so, so the sweep counts its keep period from now.
#[post("/<key>/keep")]
pub async fn keep(key: &str, cfg: &State<Config>) -> Status {
    let Some(uploads) = cfg.uploads.clone() else { return Status::NotFound };
    if !valid_token(key) {
        return Status::NotFound;
    }
    let folder = uploads.dir.join(key);
    let touched = rocket::tokio::task::spawn_blocking(move || std::fs::File::open(folder)?.set_modified(SystemTime::now())).await;
    match touched {
        Ok(Ok(())) => Status::NoContent,
        Ok(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => Status::NotFound,
        _ => Status::InternalServerError,
    }
}

#[post("/<key>?<name>", data = "<data>")]
pub async fn upload(
    key: &str,
    name: &str,
    data: Data<'_>,
    cfg: &State<Config>,
) -> Result<RawJson<String>, Status> {
    let uploads: Arc<Uploads> = cfg.uploads.clone().ok_or(Status::NotFound)?;
    if !valid_token(key) {
        return Err(Status::NotFound);
    }
    let folder = uploads.dir.join(key);
    match fs::create_dir(&folder).await {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Err(Status::Conflict),
        Err(_) => return Err(Status::InternalServerError),
    }
    let name = safe_name(name);
    let partial = folder.join(".partial");
    let result = data.open(uploads.limit.bytes()).into_file(&partial).await;
    let outcome = match result {
        Ok(written) if written.is_complete() && written.n.written > 0 => {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&partial, std::fs::Permissions::from_mode(0o644)).await;
            let _ = fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).await;
            fs::rename(&partial, folder.join(&name))
                .await
                .map(|_| written.n.written)
                .map_err(|_| Status::InternalServerError)
        }
        Ok(written) if written.is_complete() => Err(Status::BadRequest),
        Ok(_) => Err(Status::PayloadTooLarge),
        Err(_) => Err(Status::InternalServerError),
    };
    match outcome {
        Ok(size) => Ok(RawJson(
            json!({ "path": format!("{}/{key}/{name}", uploads.workspace_dir), "name": name, "size": size }).to_string(),
        )),
        Err(status) => {
            let _ = fs::remove_dir_all(&folder).await;
            Err(status)
        }
    }
}

#[delete("/<key>")]
pub async fn remove(key: &str, cfg: &State<Config>) -> Result<Status, Status> {
    let uploads = cfg.uploads.clone().ok_or(Status::NotFound)?;
    if !valid_token(key) {
        return Err(Status::NotFound);
    }
    match fs::remove_dir_all(uploads.dir.join(key)).await {
        Ok(()) => Ok(Status::NoContent),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Status::NoContent),
        Err(_) => Err(Status::InternalServerError),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rocket::http::Status;
    use rocket::local::blocking::Client;

    fn client(dir: &std::path::Path, limit: u64) -> Client {
        let uploads = Arc::new(Uploads { dir: dir.to_path_buf(), workspace_dir: "/uploads".into(), limit, keep_days: 7, store: None });
        let rocket = rocket::build()
            .manage(Config { page: "".into(), outputs: None, uploads: Some(uploads) })
            .mount("/api/uploads", routes![upload, remove, list, keep]);
        Client::untracked(rocket).unwrap()
    }

    #[test]
    fn names_cannot_escape_or_hide() {
        assert_eq!(safe_name("berkbrain-0.4.0.jar"), "berkbrain-0.4.0.jar");
        assert_eq!(safe_name("../../etc/passwd"), "_.._etc_passwd");
        assert_eq!(safe_name(".bashrc"), "bashrc");
        assert_eq!(safe_name("   "), "file");
        assert_eq!(safe_name(&"x".repeat(300)).len(), 200);
    }

    #[test]
    fn saves_a_binary_file_and_reports_the_workspace_path() {
        let temp = tempfile::tempdir().unwrap();
        let client = client(temp.path(), 1024);
        let key = "0123456789abcdef0123456789abcdef";
        let body: Vec<u8> = (0..=255u8).collect();
        let response = client.post(format!("/api/uploads/{key}?name=a%20b.jar")).body(&body).dispatch();
        assert_eq!(response.status(), Status::Ok);
        let json: serde_json::Value = serde_json::from_str(&response.into_string().unwrap()).unwrap();
        assert_eq!(json["path"], format!("/uploads/{key}/a b.jar"));
        assert_eq!(json["size"], 256);
        assert_eq!(std::fs::read(temp.path().join(key).join("a b.jar")).unwrap(), body);
        assert!(!temp.path().join(key).join(".partial").exists());
        assert_eq!(client.post(format!("/api/uploads/{key}?name=x")).body("x").dispatch().status(), Status::Conflict);
        assert_eq!(client.delete(format!("/api/uploads/{key}")).dispatch().status(), Status::NoContent);
        assert!(!temp.path().join(key).exists());
    }

    #[test]
    fn rejects_oversized_empty_and_badly_keyed_uploads_without_leaving_files() {
        let temp = tempfile::tempdir().unwrap();
        let client = client(temp.path(), 16);
        let key = "0123456789abcdef0123456789abcdef";
        assert_eq!(client.post(format!("/api/uploads/{key}?name=big")).body(vec![1u8; 17]).dispatch().status(), Status::PayloadTooLarge);
        assert_eq!(client.post(format!("/api/uploads/{key}?name=none")).body("").dispatch().status(), Status::BadRequest);
        assert_eq!(client.post("/api/uploads/not-a-key?name=x").body("x").dispatch().status(), Status::NotFound);
        assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 0);
    }

    const KEY_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const KEY_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const KEY_C: &str = "cccccccccccccccccccccccccccccccc";

    fn entry(key: &str, name: Option<&str>, modified: i64) -> Entry {
        Entry { key: key.into(), name: name.map(Into::into), size: 1, modified }
    }

    #[test]
    fn only_unmentioned_files_past_the_keep_period_and_stale_partials_expire() {
        let now = 100 * DAY_MS;
        let keep = Some(7 * DAY_MS);
        let entries = [
            entry(KEY_A, Some("old.jar"), now - 30 * DAY_MS),
            entry(KEY_B, Some("mentioned.jar"), now - 30 * DAY_MS),
            entry(KEY_C, Some("new.jar"), now - DAY_MS),
            entry("dddddddddddddddddddddddddddddddd", None, now - 2 * DAY_MS),
            entry("eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee", None, now - 60_000),
        ];
        let mentioned = HashMap::from([(KEY_B.to_owned(), vec![("c1".to_owned(), "Chat".to_owned())])]);
        let since = now - 50 * DAY_MS;
        assert_eq!(expired(&entries, Some(&mentioned), keep, since, now), [KEY_A, "dddddddddddddddddddddddddddddddd"]);
        // Until the server has watched uploads for a full keep period (chats may still be moving to it), and with no
        // chats to check or no keep period, only unfinished uploads go.
        assert_eq!(expired(&entries, Some(&mentioned), keep, now - DAY_MS, now), ["dddddddddddddddddddddddddddddddd"]);
        assert_eq!(expired(&entries, None, keep, since, now), ["dddddddddddddddddddddddddddddddd"]);
        assert_eq!(expired(&entries, Some(&mentioned), None, since, now), ["dddddddddddddddddddddddddddddddd"]);
    }

    fn put_chat(store: &Store, id: &str, title: &str, key: &str) {
        let chat = serde_json::json!({ "title": title, "messages": [
            { "id": "m1", "role": "user", "content": "see file", "refs": [{ "kind": "upload", "key": key, "path": format!("/uploads/{key}/x"), "title": "x", "size": 1 }] }
        ]});
        crate::chats::put(&mut store.conn(), id, &chat, None).unwrap();
    }

    fn make(dir: &Path, key: &str, name: &str, age_days: i64) {
        std::fs::create_dir(dir.join(key)).unwrap();
        std::fs::write(dir.join(key).join(name), b"data").unwrap();
        let when = SystemTime::now() - Duration::from_millis((age_days * DAY_MS) as u64);
        std::fs::File::open(dir.join(key)).unwrap().set_modified(when).unwrap();
    }

    #[test]
    fn the_sweep_keeps_files_a_chat_mentions_and_the_listing_names_those_chats() {
        let temp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::memory());
        let uploads = Uploads { dir: temp.path().to_path_buf(), workspace_dir: "/uploads".into(), limit: 1024, keep_days: 7, store: Some(store.clone()) };
        make(temp.path(), KEY_A, "unused.jar", 30);
        make(temp.path(), KEY_B, "used.jar", 30);
        make(temp.path(), KEY_C, "fresh.jar", 1);
        put_chat(&store, "c1", "Build the mod", KEY_B);

        let now = now_ms();
        let listed = listing(&uploads, now).unwrap();
        let files = listed["files"].as_array().unwrap();
        assert_eq!(files.len(), 3);
        assert_eq!(listed["total"], 12);
        assert_eq!(files[0]["name"], "fresh.jar");
        let used = files.iter().find(|f| f["key"] == KEY_B).unwrap();
        assert_eq!(used["chats"], serde_json::json!([{ "id": "c1", "title": "Build the mod" }]));
        assert_eq!(used["expires"], Value::Null);
        assert_eq!(used["path"], format!("/uploads/{KEY_B}/used.jar"));
        let unused = files.iter().find(|f| f["key"] == KEY_A).unwrap();
        assert_eq!(unused["expires"], now + 7 * DAY_MS, "the first listing starts the watch, so nothing goes for a week");

        // A first sweep right after the update deletes nothing; a week later the unused old file goes.
        assert_eq!(sweep(&uploads, now).unwrap(), 0);
        assert_eq!(sweep(&uploads, now + 8 * DAY_MS).unwrap(), 2, "the unused file and the one that is now 9 days old");
        assert!(!temp.path().join(KEY_A).exists());
        assert!(temp.path().join(KEY_B).exists(), "a file a chat mentions is never swept");

        // Once the chat is deleted, its file is no longer mentioned.
        crate::chats::delete(&store.conn(), "c1").unwrap();
        assert_eq!(sweep(&uploads, now + 8 * DAY_MS).unwrap(), 1);
        assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 0);
    }

    #[test]
    fn keep_restarts_a_files_keep_period_and_list_shows_finished_files() {
        let temp = tempfile::tempdir().unwrap();
        let client = client(temp.path(), 1024);
        make(temp.path(), KEY_A, "draft.jar", 30);
        std::fs::create_dir(temp.path().join(KEY_B)).unwrap();
        std::fs::write(temp.path().join(KEY_B).join(".partial"), b"half").unwrap();
        assert_eq!(client.post(format!("/api/uploads/{KEY_A}/keep")).dispatch().status(), Status::NoContent);
        let age = now_ms() - millis(std::fs::metadata(temp.path().join(KEY_A)).unwrap().modified().unwrap());
        assert!(age < 60_000);
        assert_eq!(client.post(format!("/api/uploads/{KEY_C}/keep")).dispatch().status(), Status::NotFound);
        let listed: Value = serde_json::from_str(&client.get("/api/uploads").dispatch().into_string().unwrap()).unwrap();
        assert_eq!(listed["files"].as_array().unwrap().len(), 1, "an unfinished upload isn't listed");
        assert_eq!(listed["files"][0]["chats"], Value::Null, "without stored chats the server can't say which mention it");
        assert_eq!(listed["checks_chats"], false);
    }
}
