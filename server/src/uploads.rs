//! Files the user attaches that are too large or not text (a .jar, a PDF, a zip, a long log). The page does not put
//! these in the prompt: it sends them here, the server saves them in a volume the workspace can read, and the message
//! tells the agent the path. The agent opens them with its shell like any other file.
use rocket::data::{Data, ToByteUnit};
use rocket::http::Status;
use rocket::response::content::RawJson;
use rocket::tokio::fs;
use rocket::State;
use serde_json::json;
use std::path::PathBuf;
use std::sync::Arc;

use super::{valid_token, Config};

const DEFAULT_LIMIT_MIB: u64 = 512;

pub struct Uploads {
    dir: PathBuf,
    /// Where the same folder is mounted in the workspace container.
    workspace_dir: String,
    pub limit: u64,
}

impl Uploads {
    /// `JAMMY_UPLOADS_DIR` turns uploads on. `JAMMY_WORKSPACE_UPLOADS_DIR` is the folder's path inside the workspace
    /// (default: the same path), and `JAMMY_UPLOAD_LIMIT_MIB` caps one file (default 512).
    pub fn from_env() -> Result<Option<Self>, String> {
        let var = |name| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
        let Some(dir) = var("JAMMY_UPLOADS_DIR") else { return Ok(None) };
        if !std::path::Path::new(&dir).is_dir() {
            return Err(format!("JAMMY_UPLOADS_DIR {dir} is not a folder"));
        }
        let limit = match var("JAMMY_UPLOAD_LIMIT_MIB") {
            None => DEFAULT_LIMIT_MIB,
            Some(v) => v
                .trim()
                .parse::<u64>()
                .ok()
                .filter(|n| (1..=1024 * 1024).contains(n))
                .ok_or_else(|| format!("JAMMY_UPLOAD_LIMIT_MIB must be a whole number of MiB, not {v:?}"))?,
        };
        let workspace_dir = var("JAMMY_WORKSPACE_UPLOADS_DIR").unwrap_or_else(|| dir.clone());
        Ok(Some(Self {
            dir: dir.into(),
            workspace_dir: workspace_dir.trim_end_matches('/').to_owned(),
            limit: limit * 1024 * 1024,
        }))
    }
}

/// A name the shell can use without quoting surprises: no path separators, control characters or leading dot.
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
    // One folder per attachment. A key that exists already is never overwritten.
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

/// Removes an attachment the user took off a message before sending it.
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
        let uploads = Arc::new(Uploads { dir: dir.to_path_buf(), workspace_dir: "/uploads".into(), limit });
        let rocket = rocket::build()
            .manage(Config { page: "".into(), outputs: None, uploads: Some(uploads) })
            .mount("/api/uploads", routes![upload, remove]);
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
        // The same key can't be written twice.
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
}
