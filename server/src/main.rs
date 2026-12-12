#[macro_use]
extern crate rocket;

mod auth;
mod chats;
mod commands;
mod secrets;
mod discord;
mod handoff;
mod jobs;
mod mcp;
mod memory;
mod outputs;
mod privacy;
mod replies;
mod request;
mod routing;
mod safety;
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

fn env_var(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.trim().is_empty())
}

fn random_id() -> String {
    let mut random = [0u8; 16];
    getrandom::fill(&mut random).expect("the system can provide random bytes");
    random.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn version() -> String {
    std::env::var("JAMMY_VERSION").ok().map(|v| v.trim().chars().take(40).collect::<String>()).filter(|v| !v.is_empty()).unwrap_or_else(|| "dev".into())
}

fn valid_token(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

const CONFIG_SLOT: &str = r#"<script id="jammy-config" type="application/json">{}</script>"#;

/// Fills a page's config block with `config`, which the page reads as JSON.
fn render_slot(html: &str, config: &serde_json::Value) -> Result<String, String> {
    if html.matches(CONFIG_SLOT).count() != 1 {
        return Err(format!("the page must contain {CONFIG_SLOT} exactly once"));
    }
    let config = config.to_string().replace('<', "\\u003c");
    let block = format!(r#"<script id="jammy-config" type="application/json">{config}</script>"#);
    Ok(html.replace(CONFIG_SLOT, &block))
}

fn render_page(html: &str, backend: bool, app_updates: bool, upload_limit: u64, version: &str, sign_out: bool, privacy: bool) -> Result<String, String> {
    let config = serde_json::json!({ "backend": backend, "appUpdates": app_updates, "uploadLimit": upload_limit, "version": version, "signOut": sign_out, "privacyShield": privacy });
    render_slot(html, &config)
}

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

fn job_routes() -> Vec<rocket::Route> {
    routes![jobs::list, jobs::create, jobs::update, jobs::remove, jobs::run_now, jobs::stop, jobs::runs, jobs::run_detail]
}

fn or_exit<T, E: std::fmt::Display>(result: Result<T, E>) -> T {
    result.unwrap_or_else(|e| {
        eprintln!("jammy: {e}");
        std::process::exit(1);
    })
}

#[launch]
fn rocket() -> _ {
    let web = std::path::PathBuf::from(std::env::var("JAMMY_WEB").unwrap_or_else(|_| "/app/web".into()));
    let page_path = web.join("index.html");
    let raw = or_exit(std::fs::read_to_string(&page_path).map_err(|e| format!("can't read {}: {e}", page_path.display())));
    let login_path = web.join("login.html");
    let login = or_exit(std::fs::read_to_string(&login_path).map_err(|e| format!("can't read {}: {e}", login_path.display())));
    let updater = or_exit(updates::Updater::from_env());
    let store = or_exit(store::Store::from_env()).map(Arc::new);
    let auth = Arc::new(or_exit(auth::Auth::from_env(store.clone(), &login)));
    println!("{}", auth.describe());
    let safety = safety::Safety::new(store.clone());
    let mcp = mcp::Mcp::new(store.clone());
    let privacy = privacy::Privacy::from_env(store.clone());
    let secrets = secrets::Secrets::new(store.clone());
    let workspace = or_exit(workspace::Workspace::from_env())
        .map(|w| Arc::new(w.with_safety(safety.clone()).with_mcp(mcp.clone()).with_privacy(privacy.clone()).with_secrets(secrets.clone())));
    let uploads = or_exit(uploads::Uploads::from_env(store.clone())).map(Arc::new);
    let page = or_exit(render_page(&raw, workspace.is_some(), updater.is_some(), uploads.as_ref().map_or(0, |u| u.limit), &version(), auth.sign_out(), privacy.enabled()));
    let outputs = or_exit(outputs::Outputs::from_env().map_err(|e| format!("can't open JAMMY_FILES_DIR: {e}"))).map(Arc::new);
    let zone = or_exit(jobs::Jobs::zone_from_env());
    let idle = or_exit(memory::idle_from_env());
    let digester = match (store.clone(), workspace.clone(), idle) {
        (Some(store), Some(workspace), Some(idle)) => Some((store, workspace, idle)),
        _ => None,
    };
    let replies = replies::Replies::new(store.clone());
    let jobs = store.clone().map(|store| jobs::Jobs::new(store, workspace.clone(), outputs.clone(), replies.clone(), zone));
    if jobs.is_none() {
        println!("jammy: JAMMY_DATA_DIR is not set, so scheduled jobs are off");
    }
    if workspace.is_none() {
        println!("jammy: WORKSPACE_URL is not set, so there is no model backend; chat replies will say so");
    }
    let discord = match (or_exit(discord::Settings::from_env()), store.clone()) {
        (Some(settings), Some(store)) => Some((settings, store)),
        (Some(_), None) => {
            eprintln!("jammy: DISCORD_TOKEN is set but JAMMY_DATA_DIR is not; the Discord bot needs stored chats");
            std::process::exit(1);
        }
        _ => None,
    };
    let (bot_replies, bot_workspace, bot_outputs) = (replies.clone(), workspace.clone(), outputs.clone());
    let auto_update = updater.clone().map(|updater| (updater, replies.clone()));

    let figment = rocket::Config::figment()
        .merge(("address", "0.0.0.0"))
        .merge(("port", std::env::var("ROCKET_PORT").ok().and_then(|p| p.parse::<u16>().ok()).unwrap_or(8080)))
        .merge(("log_level", "normal"));
    let sweeper = uploads.clone();
    rocket::custom(figment)
        .manage(Config { page: page.into(), outputs, uploads })
        .attach(security_headers())
        .attach(auth.fairing())
        .manage(auth)
        .mount("/", routes![index, healthz])
        .mount("/", auth::routes().0)
        .mount("/api", auth::routes().1)
        .mount("/assets", FileServer::from(web.join("assets")))
        .manage(workspace)
        .mount("/api/complete", routes![workspace::complete])
        .manage(safety)
        .mount("/api/models", routes![workspace::models, request::read_favourites, request::write_favourites])
        .mount("/api/safety", routes![safety::read, safety::write])
        .manage(privacy)
        .mount("/api/privacy", routes![privacy::read, privacy::create, privacy::update, privacy::remove])
        .manage(mcp)
        .mount("/api/mcp", routes![mcp::list, mcp::create, mcp::update, mcp::remove, mcp::test])
        .manage(secrets)
        .mount("/api/secrets", routes![secrets::list, secrets::create, secrets::update, secrets::remove, secrets::forget_script])
        .mount("/internal/secrets", routes![secrets::run])
        .mount("/api/browser", routes![workspace::browser])
        .manage(memory::MemoryTab::new(store.clone(), idle))
        .mount("/api/memory", routes![memory::list, memory::read, memory::write, memory::remove])
        .mount("/api/shell-jobs", routes![workspace::read_shell_job, workspace::cancel_shell_job])
        .manage(chats::Chats::new(store.clone()))
        .manage(routing::Log::new(store.clone()))
        .mount("/api/routing", routes![routing::read])
        .mount("/api/chats", routes![chats::index, chats::read, chats::write, chats::remove])
        .mount("/api/persona", routes![request::read_persona, request::write_persona])
        .mount("/api/attachments", routes![chats::attachment, chats::save_attachment])
        .manage(replies)
        .mount("/api/reply", routes![replies::start, replies::read, replies::stop, replies::approve])
        .mount("/api/outputs", routes![outputs::download])
        .mount("/api/uploads", routes![uploads::list, uploads::upload, uploads::keep, uploads::remove])
        .manage(updater)
        .mount("/api/update", routes![updates::status, updates::start])
        .manage(handoff::Handoffs::default())
        .mount("/api/handoff", routes![handoff::create, handoff::claim])
        .manage(jobs.clone())
        .mount("/api/jobs", job_routes())
        .mount("/internal/jobs", job_routes())
        .attach(AdHoc::on_liftoff("Job scheduler, upload sweeper, memory digester and auto updates", move |_| {
            Box::pin(async move {
                if let Some(jobs) = jobs {
                    jobs::run_scheduler(jobs);
                }
                if let Some(uploads) = sweeper {
                    uploads::run_sweeper(uploads);
                }
                if let Some((store, workspace, idle)) = digester {
                    memory::run_digester(store, workspace, idle);
                }
                if let Some((updater, replies)) = auto_update {
                    updates::run_auto(updater, replies);
                }
                if let Some((settings, store)) = discord {
                    discord::start(settings, store, bot_replies, bot_workspace, bot_outputs);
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
        let rendered = render_page(&page, false, true, 0, "abc123", true, false).unwrap();
        assert_eq!(
            rendered,
            r#"<head><script id="jammy-config" type="application/json">{"appUpdates":true,"backend":false,"privacyShield":false,"signOut":true,"uploadLimit":0,"version":"abc123"}</script></head>"#
        );
        assert!(render_page("<head></head>", false, false, 0, "dev", false, false).is_err());
        assert!(render_page(&format!("{CONFIG_SLOT}{CONFIG_SLOT}"), false, false, 0, "dev", false, false).is_err());
    }
}
