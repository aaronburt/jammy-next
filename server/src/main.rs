//! Jammy server: serves the Jammy page and its assets, keeps live replies, and hands chats between devices.
//!
//! Replies are answered by the workspace container's agent sidecar (see workspace.rs and ../workspace); without it they
//! end with a "no backend configured" error.
//!
//! Config comes from the environment (.env via docker compose), never the page:
//!      WORKSPACE_URL and WORKSPACE_TOKEN (the agent sidecar in the workspace container, see workspace.rs),
//!      JAMMY_WEB (the web folder with index.html and assets/, default /app/web),
//!      JAMMY_FILES_DIR and JAMMY_WORKSPACE_FILES_DIR (generated files, see outputs.rs),
//!      JAMMY_UPLOADS_DIR, JAMMY_WORKSPACE_UPLOADS_DIR and JAMMY_UPLOAD_LIMIT_MIB (attached files the workspace opens, see uploads.rs),
//!      JAMMY_DATA_DIR and JAMMY_TIMEZONE (the SQLite database and the zone for scheduled jobs, see store.rs and jobs.rs),
//!      JAMMY_UPDATER_URL and JAMMY_UPDATER_TOKEN (Settings -> App updates, see updates.rs).

#[macro_use]
extern crate rocket;

mod handoff;
mod jobs;
mod outputs;
mod replies;
mod store;
mod updates;
mod uploads;
mod workspace;

use rocket::fairing::AdHoc;
use rocket::fs::FileServer;
use rocket::http::Header;
use rocket::response::content::RawHtml;
use rocket::State;
use std::sync::Arc;

#[derive(Clone)]
struct Config {
    page: Arc<str>,
    outputs: Option<Arc<outputs::Outputs>>,
    uploads: Option<Arc<uploads::Uploads>>,
}

/// Reply, handoff and file ids are 32 hex characters.
fn valid_token(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The page carries an empty config block that the server fills in when it starts.
const CONFIG_SLOT: &str = r#"<script id="jammy-config" type="application/json">{}</script>"#;

/// Fill in the page's config block. Fails at startup if the page has no config block.
fn render_page(html: &str, backend: bool, app_updates: bool, upload_limit: u64) -> Result<String, String> {
    if html.matches(CONFIG_SLOT).count() != 1 {
        return Err(format!("the page must contain {CONFIG_SLOT} exactly once"));
    }
    let config = serde_json::json!({ "backend": backend, "appUpdates": app_updates, "uploadLimit": upload_limit })
        .to_string()
        .replace('<', "\\u003c");
    let block = format!(r#"<script id="jammy-config" type="application/json">{config}</script>"#);
    Ok(html.replace(CONFIG_SLOT, &block))
}

/// The page loads only its own scripts, styles and fonts, and talks only to this server.
const CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data: blob:; \
    font-src 'self'; connect-src 'self'; frame-src blob:; object-src 'none'; base-uri 'none'; \
    form-action 'none'; frame-ancestors 'none'";

fn security_headers() -> AdHoc {
    AdHoc::on_response("Security headers", |req, res| {
        Box::pin(async move {
            for (name, value) in [
                ("Content-Security-Policy", CSP),
                ("X-Content-Type-Options", "nosniff"),
                ("Referrer-Policy", "no-referrer"),
            ] {
                if !res.headers().contains(name) {
                    res.set_header(Header::new(name, value));
                }
            }
            if req.uri().path().starts_with("/assets/") {
                res.set_header(Header::new("Cache-Control", "no-cache"));
            }
        })
    })
}

#[get("/")]
fn index(cfg: &State<Config>) -> RawHtml<String> {
    RawHtml(cfg.page.to_string())
}

#[get("/healthz")]
fn healthz() -> &'static str {
    "ok\n"
}

/// The jobs API. The page uses it at /api/jobs, and the agent's job tools at /internal/jobs, where it needs the token.
fn job_routes() -> Vec<rocket::Route> {
    routes![jobs::list, jobs::create, jobs::update, jobs::remove, jobs::run_now, jobs::stop, jobs::runs, jobs::run_detail]
}

#[launch]
fn rocket() -> _ {
    let web = std::path::PathBuf::from(std::env::var("JAMMY_WEB").unwrap_or_else(|_| "/app/web".into()));
    let page_path = web.join("index.html");
    let raw = std::fs::read_to_string(&page_path).unwrap_or_else(|e| {
        eprintln!("jammy: can't read {}: {e}", page_path.display());
        std::process::exit(1);
    });
    let updater = updates::Updater::from_env().unwrap_or_else(|e| {
        eprintln!("jammy: {e}");
        std::process::exit(1);
    });
    let workspace = workspace::Workspace::from_env().unwrap_or_else(|e| {
        eprintln!("jammy: {e}");
        std::process::exit(1);
    }).map(Arc::new);
    let uploads = uploads::Uploads::from_env().unwrap_or_else(|e| {
        eprintln!("jammy: {e}");
        std::process::exit(1);
    }).map(Arc::new);
    let page = render_page(&raw, workspace.is_some(), updater.is_some(), uploads.as_ref().map_or(0, |u| u.limit)).unwrap_or_else(|e| {
        eprintln!("jammy: {e}");
        std::process::exit(1);
    });
    let outputs = outputs::Outputs::from_env().unwrap_or_else(|e| {
        eprintln!("jammy: can't open JAMMY_FILES_DIR: {e}");
        std::process::exit(1);
    }).map(Arc::new);
    let store = store::Store::from_env().unwrap_or_else(|e| {
        eprintln!("jammy: {e}");
        std::process::exit(1);
    });
    let zone = jobs::Jobs::zone_from_env().unwrap_or_else(|e| {
        eprintln!("jammy: {e}");
        std::process::exit(1);
    });
    let jobs = store.map(|store| jobs::Jobs::new(store, workspace.clone(), outputs.clone(), zone));
    if jobs.is_none() {
        println!("jammy: JAMMY_DATA_DIR is not set, so scheduled jobs are off");
    }
    if workspace.is_none() {
        println!("jammy: WORKSPACE_URL is not set, so there is no model backend; chat replies will say so");
    }

    let figment = rocket::Config::figment()
        .merge(("address", "0.0.0.0"))
        .merge(("port", std::env::var("ROCKET_PORT").ok().and_then(|p| p.parse::<u16>().ok()).unwrap_or(8080)))
        .merge(("log_level", "normal"));
    rocket::custom(figment)
        .manage(Config { page: page.into(), outputs, uploads })
        .attach(security_headers())
        .mount("/", routes![index, healthz])
        .mount("/assets", FileServer::from(web.join("assets")))
        .manage(workspace)
        .mount("/api/complete", routes![workspace::complete])
        .mount("/api/shell-jobs", routes![workspace::read_shell_job, workspace::cancel_shell_job])
        .manage(replies::Replies::default())
        .mount("/api/reply", routes![replies::start, replies::read, replies::stop, replies::approve])
        .mount("/api/outputs", routes![outputs::download])
        .mount("/api/uploads", routes![uploads::upload, uploads::remove])
        .manage(updater)
        .mount("/api/update", routes![updates::status, updates::start])
        .manage(handoff::Handoffs::default())
        .mount("/api/handoff", routes![handoff::create, handoff::claim])
        .manage(jobs.clone())
        .mount("/api/jobs", job_routes())
        .mount("/internal/jobs", job_routes())
        .attach(AdHoc::on_liftoff("Job scheduler", move |_| {
            Box::pin(async move {
                if let Some(jobs) = jobs {
                    jobs::run_scheduler(jobs);
                }
            })
        }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_config_block_is_filled_in_once_and_cannot_break_out_of_its_script() {
        let page = format!("<head>{CONFIG_SLOT}</head>");
        let rendered = render_page(&page, false, true, 0).unwrap();
        assert_eq!(
            rendered,
            r#"<head><script id="jammy-config" type="application/json">{"appUpdates":true,"backend":false,"uploadLimit":0}</script></head>"#
        );
        assert!(render_page("<head></head>", false, false, 0).is_err());
        assert!(render_page(&format!("{CONFIG_SLOT}{CONFIG_SLOT}"), false, false, 0).is_err());
    }
}
