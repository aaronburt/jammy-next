//! The shell safety mode: `auto` (the check allows or blocks each command by itself), `approval` (risky commands wait for
//! the user's answer) or `off`. The classifier itself runs in the workspace (see ../workspace/sidecar/risk.py);
//! this is the choice made in the page, kept in the server's database so it applies to every device and to scheduled jobs.
//! The workspace's `SHELL_RISK` is the default until someone chooses. The server adds the choice to each reply it starts
//! (`Workspace::reply`), and drops any `shell_risk` the page sent, so only this setting decides.
use super::store::Store;
use super::workspace::Workspace;
use rocket::http::Status;
use rocket::response::content::RawJson;
use rocket::data::{Data, ToByteUnit};
use rocket::State;
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use std::sync::Arc;

const KEY: &str = "shell_risk";
pub const MODES: [&str; 3] = ["auto", "approval", "off"];

#[derive(Clone, Default)]
pub struct Safety(Option<Arc<Store>>);

impl Safety {
    pub fn new(store: Option<Arc<Store>>) -> Self {
        Self(store)
    }

    /// Whether a choice can be kept at all (it needs JAMMY_DATA_DIR).
    pub fn can_save(&self) -> bool {
        self.0.is_some()
    }

    /// `auto`, `approval` or `off` once someone has chosen, `None` while the workspace's default applies.
    pub fn mode(&self) -> Option<String> {
        let store = self.0.as_ref()?;
        let conn = store.conn();
        conn.query_row("SELECT value FROM settings WHERE key = ?1", [KEY], |row| row.get::<_, String>(0))
            .optional()
            .ok()
            .flatten()
            .filter(|mode| MODES.contains(&mode.as_str()))
    }

    /// `None` goes back to the workspace's default.
    pub fn set(&self, mode: Option<&str>) -> Result<(), String> {
        let store = self.0.as_ref().ok_or("Jammy has nowhere to save this. Set JAMMY_DATA_DIR.")?;
        let conn = store.conn();
        let done = match mode {
            Some(mode) => conn.execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![KEY, mode],
            ),
            None => conn.execute("DELETE FROM settings WHERE key = ?1", [KEY]),
        };
        done.map(|_| ()).map_err(|e| format!("can't save the setting: {e}"))
    }

    /// The request body for the workspace: the page's own `shell_risk` removed and the saved choice added.
    pub fn apply(&self, body: Vec<u8>) -> Vec<u8> {
        let mode = self.mode();
        let Ok(Value::Object(mut object)) = serde_json::from_slice::<Value>(&body) else {
            return body;
        };
        if mode.is_none() && !object.contains_key("shell_risk") {
            return body;
        }
        object.remove("shell_risk");
        if let Some(mode) = mode {
            object.insert("shell_risk".into(), Value::String(mode));
        }
        serde_json::to_vec(&Value::Object(object)).unwrap_or(body)
    }
}

async fn describe(workspace: &Workspace, safety: &Safety) -> Result<Value, Status> {
    let info = workspace.safety().await.map_err(|_| Status::BadGateway)?;
    let default = info["default"].as_str().unwrap_or("off");
    let setting = safety.mode();
    Ok(json!({
        "mode": setting.as_deref().unwrap_or(default),
        "setting": setting,
        "default": default,
        "ask_at": info["ask_at"],
        "model": info["model"],
        "can_save": safety.can_save(),
    }))
}

/// What the page shows: the effective mode (`auto`, `approval` or `off`), whether it was chosen or is the `.env` default, the
/// threshold and the classifier model.
#[get("/")]
pub async fn read(workspace: &State<Option<Arc<Workspace>>>, safety: &State<Safety>) -> Result<RawJson<String>, Status> {
    let workspace = workspace.inner().as_ref().ok_or(Status::ServiceUnavailable)?;
    describe(workspace, safety).await.map(|value| RawJson(value.to_string()))
}

/// `{"mode": "auto" | "approval" | "off" | "default"}`. `default` goes back to what `SHELL_RISK` says.
#[put("/", data = "<data>")]
pub async fn write(
    data: Data<'_>,
    workspace: &State<Option<Arc<Workspace>>>,
    safety: &State<Safety>,
) -> Result<RawJson<String>, (Status, String)> {
    let workspace = workspace.inner().as_ref().ok_or((Status::ServiceUnavailable, "No backend is configured.".to_owned()))?;
    let body = data.open(1.kibibytes()).into_bytes().await.map_err(|_| (Status::BadRequest, "Unreadable request.".to_owned()))?;
    let choice: Value = serde_json::from_slice(&body).map_err(|_| (Status::BadRequest, "Send JSON like {\"mode\": \"auto\"}.".to_owned()))?;
    let mode = match choice["mode"].as_str().unwrap_or_default() {
        "default" => None,
        mode if MODES.contains(&mode) => Some(mode),
        _ => return Err((Status::BadRequest, "mode must be auto, approval, off or default".into())),
    };
    if !safety.can_save() {
        return Err((Status::ServiceUnavailable, "Jammy has nowhere to save this. Set JAMMY_DATA_DIR.".into()));
    }
    safety.set(mode).map_err(|e| (Status::InternalServerError, e))?;
    describe(workspace, safety).await.map(|value| RawJson(value.to_string())).map_err(|s| (s, "The workspace didn't answer.".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn safety() -> Safety {
        Safety::new(Some(Arc::new(Store::memory())))
    }

    async fn client(workspace: Option<Arc<Workspace>>, safety: Safety) -> rocket::local::asynchronous::Client {
        rocket::local::asynchronous::Client::tracked(
            rocket::build().manage(workspace).manage(safety).mount("/api/safety", routes![read, write]),
        )
        .await
        .unwrap()
    }

    /// A workspace that answers `GET /safety` like the sidecar does.
    async fn sidecar() -> Arc<Workspace> {
        use rocket::tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = rocket::tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        rocket::tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 2048];
                let _ = socket.read(&mut buf).await;
                let body = r#"{"default":"off","ask_at":"high","model":"risk-model"}"#;
                let response = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });
        Arc::new(Workspace::new(&url, "x"))
    }

    #[rocket::async_test]
    async fn the_page_reads_and_changes_the_mode_and_it_sticks() {
        let client = client(Some(sidecar().await), safety()).await;
        let read = |body: String| serde_json::from_str::<Value>(&body).unwrap();
        let first = read(client.get("/api/safety").dispatch().await.into_string().await.unwrap());
        assert_eq!((first["mode"].as_str(), first["setting"].is_null(), first["can_save"].as_bool()), (Some("off"), true, Some(true)));
        assert_eq!((first["ask_at"].as_str(), first["model"].as_str()), (Some("high"), Some("risk-model")));
        let put = |mode: &str| format!(r#"{{"mode":"{mode}"}}"#);
        let auto = read(client.put("/api/safety").body(put("auto")).dispatch().await.into_string().await.unwrap());
        assert_eq!((auto["mode"].as_str(), auto["setting"].as_str()), (Some("auto"), Some("auto")));
        let again = read(client.get("/api/safety").dispatch().await.into_string().await.unwrap());
        assert_eq!(again["mode"], "auto");
        let approval = read(client.put("/api/safety").body(put("approval")).dispatch().await.into_string().await.unwrap());
        assert_eq!((approval["mode"].as_str(), approval["setting"].as_str()), (Some("approval"), Some("approval")));
        let back = read(client.put("/api/safety").body(put("default")).dispatch().await.into_string().await.unwrap());
        assert_eq!((back["mode"].as_str(), back["setting"].is_null()), (Some("off"), true));
        assert_eq!(client.put("/api/safety").body(put("sometimes")).dispatch().await.status(), Status::BadRequest);
        assert_eq!(client.put("/api/safety").body("nope").dispatch().await.status(), Status::BadRequest);
    }

    #[rocket::async_test]
    async fn without_a_database_or_a_backend_the_mode_cannot_be_changed() {
        let no_store = client(Some(sidecar().await), Safety::default()).await;
        assert_eq!(no_store.put("/api/safety").body(r#"{"mode":"auto"}"#).dispatch().await.status(), Status::ServiceUnavailable);
        let info = no_store.get("/api/safety").dispatch().await.into_string().await.unwrap();
        assert!(info.contains(r#""can_save":false"#));
        let no_backend = client(None, safety()).await;
        assert_eq!(no_backend.get("/api/safety").dispatch().await.status(), Status::ServiceUnavailable);
    }

    #[test]
    fn a_choice_is_kept_changed_and_cleared() {
        let safety = safety();
        assert_eq!(safety.mode(), None);
        safety.set(Some("auto")).unwrap();
        assert_eq!(safety.mode().as_deref(), Some("auto"));
        safety.set(Some("approval")).unwrap();
        assert_eq!(safety.mode().as_deref(), Some("approval"));
        safety.set(Some("off")).unwrap();
        assert_eq!(safety.mode().as_deref(), Some("off"));
        safety.set(None).unwrap();
        assert_eq!(safety.mode(), None);
        assert!(Safety::default().set(Some("auto")).is_err());
    }

    #[test]
    fn the_saved_choice_replaces_whatever_the_page_sent() {
        let safety = safety();
        let body = br#"{"messages":[],"shell_risk":"off"}"#.to_vec();
        assert_eq!(safety.apply(body.clone()), br#"{"messages":[]}"#.to_vec(), "no choice: the page can't set one");
        safety.set(Some("auto")).unwrap();
        let sent: Value = serde_json::from_slice(&safety.apply(body)).unwrap();
        assert_eq!(sent["shell_risk"], "auto");
        let plain = br#"{"messages":[]}"#.to_vec();
        safety.set(None).unwrap();
        assert_eq!(safety.apply(plain.clone()), plain, "untouched when there is nothing to add");
        assert_eq!(safety.apply(b"not json".to_vec()), b"not json".to_vec());
    }
}
