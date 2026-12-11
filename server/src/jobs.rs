use super::chats;
use super::replies::{self, build_reply, Log, Replies};
use super::request;
use super::store::Store;
use super::workspace::Workspace;
use super::{env_var, outputs::Outputs, random_id, valid_token};
use chrono::{DateTime, TimeZone, Utc};
use chrono_tz::Tz;
use croner::Cron;
use rocket::data::{Data, ToByteUnit};
use rocket::http::Status;
use rocket::request::{FromRequest, Outcome, Request};
use rocket::response::content::RawJson;
use rocket::tokio::{
    self,
    sync::watch,
    time::{interval, MissedTickBehavior},
};
use rocket::State;
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const KEEP_RUNS: i64 = 20;
const MAX_CONTENT: usize = 200 * 1024;
const TICK: Duration = Duration::from_secs(10);

pub struct Job {
    id: String,
    name: String,
    schedule: String,
    timezone: String,
    prompt: String,
    /// The reasoning effort, `None` for Auto.
    effort: Option<&'static str>,
    once: bool,
    enabled: bool,
    next_run: Option<i64>,
    created: i64,
    last_run: Option<i64>,
    last_status: Option<String>,
    last_run_id: Option<String>,
    chat_id: Option<String>,
}

/// The `level` column holds the effort (`auto`, `low`, `medium` or `high`). Jobs saved before the effort picker hold
/// a thinking level (`quick`, `deep` or `critical`), which reads as low, medium or high.
const COLUMNS: &str = "id, name, schedule, timezone, prompt, level, once, enabled, next_run, created, last_run, last_status, last_run_id, chat_id";

fn job_from(row: &Row) -> rusqlite::Result<Job> {
    Ok(Job {
        id: row.get(0)?,
        name: row.get(1)?,
        schedule: row.get(2)?,
        timezone: row.get(3)?,
        prompt: row.get(4)?,
        effort: request::parse_effort(&row.get::<_, String>(5)?).flatten(),
        once: row.get(6)?,
        enabled: row.get(7)?,
        next_run: row.get(8)?,
        created: row.get(9)?,
        last_run: row.get(10)?,
        last_status: row.get(11)?,
        last_run_id: row.get(12)?,
        chat_id: row.get(13)?,
    })
}

fn now() -> i64 {
    Utc::now().timestamp()
}

fn parse_schedule(schedule: &str) -> Result<Cron, String> {
    if !schedule.starts_with('@') && schedule.split_whitespace().count() != 5 {
        return Err("The schedule needs five fields: minute hour day-of-month month day-of-week, for example 0 9 * * 1-5 for 9:00 on weekdays.".into());
    }
    Cron::from_str(schedule).map_err(|e| format!("That isn't a valid schedule: {e}"))
}

fn next_after(schedule: &str, timezone: &str, after: i64) -> Result<i64, String> {
    let zone: Tz = timezone.parse().map_err(|_| format!("{timezone} isn't a time zone name, such as Europe/London."))?;
    let from: DateTime<Tz> = Utc.timestamp_opt(after, 0).single().ok_or("That time is out of range.")?.with_timezone(&zone);
    parse_schedule(schedule)?
        .find_next_occurrence(&from, false)
        .map(|at| at.timestamp())
        .map_err(|_| "That schedule never comes up.".into())
}

struct Fields {
    name: String,
    schedule: String,
    timezone: String,
    prompt: String,
    effort: &'static str,
    once: bool,
    enabled: bool,
}

fn text_field(body: &Value, key: &str, old: Option<&str>, max: usize, one_line: bool) -> Result<String, String> {
    let value = match body.get(key) {
        Some(Value::String(s)) => s.trim().to_owned(),
        Some(_) => return Err(format!("{key} must be text.")),
        None => old.unwrap_or_default().to_owned(),
    };
    if value.is_empty() {
        return Err(format!("{key} is required."));
    }
    if value.chars().count() > max {
        return Err(format!("{key} can be at most {max} characters."));
    }
    if one_line && value.chars().any(char::is_control) {
        return Err(format!("{key} must be a single line."));
    }
    Ok(value)
}

fn flag(body: &Value, key: &str, old: bool) -> Result<bool, String> {
    match body.get(key) {
        None => Ok(old),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(format!("{key} must be true or false.")),
    }
}

/// `effort` (auto, low, medium or high), or `level` (quick, deep or critical) from callers older than the effort picker.
fn effort_field(body: &Value, old: Option<&'static str>) -> Result<&'static str, String> {
    let key = if body.get("effort").is_some() { "effort" } else { "level" };
    let Some(value) = body.get(key) else { return Ok(old.unwrap_or("auto")) };
    let effort = value.as_str().and_then(request::parse_effort).ok_or(format!("{key} must be auto, low, medium or high."))?;
    Ok(effort.unwrap_or("auto"))
}

fn read_fields(body: &Value, old: Option<&Job>, default_zone: &str) -> Result<Fields, String> {
    if !body.is_object() {
        return Err("The request must be a JSON object.".into());
    }
    let fields = Fields {
        name: text_field(body, "name", old.map(|j| j.name.as_str()), 80, true)?,
        schedule: text_field(body, "schedule", old.map(|j| j.schedule.as_str()), 100, true)?,
        timezone: text_field(body, "timezone", Some(old.map_or(default_zone, |j| j.timezone.as_str())), 64, true)?,
        prompt: text_field(body, "prompt", old.map(|j| j.prompt.as_str()), 8000, false)?,
        effort: effort_field(body, old.and_then(|j| j.effort))?,
        once: flag(body, "once", old.is_some_and(|j| j.once))?,
        enabled: flag(body, "enabled", old.is_none_or(|j| j.enabled))?,
    };
    next_after(&fields.schedule, &fields.timezone, 0).map(drop)?;
    Ok(fields)
}

fn cut_to_limit(mut content: String) -> String {
    if content.len() > MAX_CONTENT {
        let mut end = MAX_CONTENT;
        while !content.is_char_boundary(end) {
            end -= 1;
        }
        content.truncate(end);
        content.push_str("\n\n[The rest of this run's output was cut.]");
    }
    content
}

/// The run's request: the job's instructions, its earlier runs (from the job's chat) as history, then its prompt.
fn request_body(conn: &Connection, job: &Job, run_id: &str) -> Value {
    let (effort, line) = request::effort(job.effort);
    let system = format!(
        "This is the scheduled job \"{}\", started by Jammy's scheduler, not by a person typing. It runs unattended: nobody is there to answer questions, so don't ask any; make sensible choices and say which you made. Jammy's safety check may block a risky command or tool call, with a safer way to try, or hold it for the user to approve later; if it is blocked, denied or nobody answers in time, try the safer way if it still does the job, otherwise carry on without it and say so. Earlier runs of this job, if any, come before this one in the conversation: use them to notice what changed and don't repeat work that is already done. Finish with a short report of what you did and found, written for someone who reads it later.{}",
        job.name,
        line.map(|l| format!("\n{l}")).unwrap_or_default()
    );
    let chat_id: Option<String> = conn.query_row("SELECT chat_id FROM jobs WHERE id = ?1", [&job.id], |r| r.get(0)).optional().ok().flatten().flatten();
    json!({
        "chat_id": run_id,
        "job": true,
        "messages": request::for_job(conn, chat_id.as_deref(), &system, &job.prompt),
        "stream": true,
        "reasoning_effort": effort,
    })
}

/// Add a run to the end of its job's chat (making the chat on the first run, or if someone deleted it): the prompt,
/// and an assistant message waiting for the run's reply. The message and the reply share the run's id.
fn add_run(conn: &mut Connection, job_id: &str, name: &str, prompt: &str, run_id: &str, started: i64) -> Result<String, String> {
    let at = started * 1000;
    let question = json!({ "id": random_id(), "role": "user", "content": prompt, "t": at });
    let answer = json!({ "id": run_id, "role": "assistant", "content": "", "t": at, "tt": [], "reply": run_id });
    let current: Option<String> = conn.query_row("SELECT chat_id FROM jobs WHERE id = ?1", [job_id], |r| r.get(0)).optional().map_err(|e| e.to_string())?.flatten();
    let chat_id = chats::append(conn, current.as_deref(), name, "scheduled", &[question, answer]).map_err(|e| format!("{e:?}"))?;
    conn.execute("UPDATE jobs SET chat_id = ?2 WHERE id = ?1", params![job_id, chat_id]).map_err(|e| e.to_string())?;
    conn.execute("UPDATE runs SET chat_id = ?2 WHERE id = ?1", params![run_id, chat_id]).map_err(|e| e.to_string())?;
    Ok(chat_id)
}

/// Wait for a run's reply to end, then read its status, text, error and files from the reply's log.
async fn outcome(mut log: watch::Receiver<Log>) -> (&'static str, String, Option<String>, Option<String>) {
    while log.borrow_and_update().finished.is_none() {
        if log.changed().await.is_err() {
            break;
        }
    }
    let frames = log.borrow().frames.clone();
    let (content, meta) = build_reply(&frames, 0);
    let last: Value = frames
        .last()
        .and_then(|f| std::str::from_utf8(f).ok())
        .and_then(|f| f.strip_prefix("data: "))
        .and_then(|f| serde_json::from_str(f.trim_end()).ok())
        .unwrap_or(Value::Null);
    match last["type"].as_str() {
        Some("done") if meta.contains_key("error") => ("error", content, meta["error"].as_str().map(plain), None),
        Some("done") => ("ok", content, None, meta.get("outputs").map(Value::to_string)),
        Some("stopped") => ("stopped", content, None, None),
        _ => ("error", content, Some(last["message"].as_str().unwrap_or("The run ended without finishing.").to_owned()), None),
    }
}

/// An error message the reply log built for the page, without its markup.
fn plain(html: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            c if !in_tag => out.push(c),
            _ => {}
        }
    }
    [("&lt;", "<"), ("&gt;", ">"), ("&quot;", "\""), ("&#39;", "'"), ("&amp;", "&")].iter().fold(out, |text, (from, to)| text.replace(from, to))
}

#[derive(Debug, PartialEq)]
pub enum Refused {
    Busy,
    NoBackend,
}

const RESTARTED: &str = "Jammy restarted during this run.";

pub struct Jobs {
    store: Arc<Store>,
    workspace: Option<Arc<Workspace>>,
    outputs: Option<Arc<Outputs>>,
    replies: Replies,
    zone: Tz,
    /// The running jobs, each with its run's id (which is also its reply's id).
    running: Mutex<HashMap<String, String>>,
}

impl Jobs {
    pub fn new(store: impl Into<Arc<Store>>, workspace: Option<Arc<Workspace>>, outputs: Option<Arc<Outputs>>, replies: Replies, zone: Tz) -> Arc<Self> {
        let store = store.into();
        let mut conn = store.conn();
        // A run cut off by a restart: its reply is gone, so its message in the job's chat says so.
        let cut: Vec<(String, Option<String>)> = conn
            .prepare("SELECT id, chat_id FROM runs WHERE status = 'running'")
            .and_then(|mut s| s.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect())
            .expect("the runs table exists");
        for (run, chat) in cut.iter().filter_map(|(run, chat)| Some((run, chat.as_deref()?))) {
            let error = json!(format!("<b>The scheduled run failed.</b> {RESTARTED}"));
            let _ = chats::finish_reply(&mut conn, chat, run, run, |_| (String::new(), Map::from_iter([("error".into(), error)])));
        }
        conn.execute("UPDATE runs SET status = 'error', finished = ?1, error = ?2 WHERE status = 'running'", params![now(), RESTARTED])
            .expect("the runs table exists");
        conn.execute("UPDATE jobs SET last_status = 'error' WHERE last_status = 'running'", []).expect("the jobs table exists");
        drop(conn);
        Arc::new(Self { store, workspace, outputs, replies, zone, running: Mutex::default() })
    }

    pub fn zone_from_env() -> Result<Tz, String> {
        let name = ["JAMMY_TIMEZONE", "TZ"]
            .iter()
            .find_map(|name| env_var(name))
            .unwrap_or_else(|| "UTC".into());
        name.trim().parse().map_err(|_| format!("{name} isn't a time zone name, such as Europe/London (set JAMMY_TIMEZONE)"))
    }

    fn all(&self) -> rusqlite::Result<Vec<Job>> {
        let conn = self.store.conn();
        let mut statement = conn.prepare(&format!("SELECT {COLUMNS} FROM jobs ORDER BY created, id"))?;
        let rows = statement.query_map([], job_from)?.collect();
        rows
    }

    fn get(&self, id: &str) -> rusqlite::Result<Option<Job>> {
        self.store
            .conn()
            .query_row(&format!("SELECT {COLUMNS} FROM jobs WHERE id = ?1"), [id], job_from)
            .optional()
    }

    #[cfg(test)]
    fn is_running(&self, id: &str) -> bool {
        self.running.lock().unwrap().contains_key(id)
    }

    fn view(&self, job: &Job) -> Value {
        let run = self.running.lock().unwrap().get(&job.id).cloned();
        json!({
            "id": job.id, "name": job.name, "schedule": job.schedule, "timezone": job.timezone, "prompt": job.prompt,
            "effort": job.effort.unwrap_or("auto"), "once": job.once, "enabled": job.enabled, "next_run": job.next_run, "created": job.created,
            "last_run": job.last_run, "last_status": job.last_status, "last_run_id": job.last_run_id, "chat_id": job.chat_id,
            "running": run.is_some(),
            "waiting": run.is_some_and(|run| self.replies.waiting(&run)),
        })
    }

    fn create(&self, body: &Value) -> Result<Job, String> {
        let fields = read_fields(body, None, &self.zone.to_string())?;
        let id = random_id();
        let next = fields.enabled.then(|| next_after(&fields.schedule, &fields.timezone, now())).transpose()?;
        self.store
            .conn()
            .execute(
                "INSERT INTO jobs (id, name, schedule, timezone, prompt, level, once, enabled, next_run, created)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![id, fields.name, fields.schedule, fields.timezone, fields.prompt, fields.effort, fields.once, fields.enabled, next, now()],
            )
            .map_err(|e| e.to_string())?;
        self.get(&id).map_err(|e| e.to_string())?.ok_or_else(|| "The job vanished.".into())
    }

    fn update(&self, old: &Job, body: &Value) -> Result<Job, String> {
        let fields = read_fields(body, Some(old), &self.zone.to_string())?;
        let next = fields.enabled.then(|| next_after(&fields.schedule, &fields.timezone, now())).transpose()?;
        self.store
            .conn()
            .execute(
                "UPDATE jobs SET name = ?2, schedule = ?3, timezone = ?4, prompt = ?5, level = ?6, once = ?7, enabled = ?8, next_run = ?9
                 WHERE id = ?1",
                params![old.id, fields.name, fields.schedule, fields.timezone, fields.prompt, fields.effort, fields.once, fields.enabled, next],
            )
            .map_err(|e| e.to_string())?;
        self.get(&old.id).map_err(|e| e.to_string())?.ok_or_else(|| "The job vanished.".into())
    }

    pub fn start(self: &Arc<Self>, job: Job) -> Result<String, Refused> {
        if self.workspace.is_none() {
            return Err(Refused::NoBackend);
        }
        let run_id = random_id();
        {
            let mut running = self.running.lock().unwrap();
            if running.contains_key(&job.id) {
                return Err(Refused::Busy);
            }
            running.insert(job.id.clone(), run_id.clone());
        }
        let started = now();
        {
            let conn = self.store.conn();
            let _ = conn.execute("INSERT INTO runs (id, job_id, started, status) VALUES (?1, ?2, ?3, 'running')", params![run_id, job.id, started]);
            let _ = conn.execute(
                "UPDATE jobs SET last_run = ?2, last_status = 'running', last_run_id = ?3 WHERE id = ?1",
                params![job.id, started, run_id],
            );
        }
        tokio::spawn(self.clone().execute(job, run_id.clone(), started));
        Ok(run_id)
    }

    /// Run the job as a reply, like the page's and Discord's, written into the job's chat. While it runs the page
    /// shows it live, and a command that needs approval waits there, with a "Needs approval" badge in History.
    async fn execute(self: Arc<Self>, job: Job, run_id: String, started: i64) {
        let body = request_body(&self.store.conn(), &job, &run_id);
        let (store, job_id, name, prompt, run) = (self.store.clone(), job.id.clone(), job.name.clone(), job.prompt.clone(), run_id.clone());
        let added = tokio::task::spawn_blocking(move || add_run(&mut store.conn(), &job_id, &name, &prompt, &run, started))
            .await
            .unwrap_or_else(|e| Err(e.to_string()));
        let log = match added {
            Ok(chat_id) => replies::launch(&self.replies, self.outputs.clone(), self.workspace.clone(), run_id.clone(), body, Some((chat_id, run_id.clone())))
                .ok()
                .and_then(|()| self.replies.follow(&run_id))
                .ok_or_else(|| "Too many replies are running at once.".to_owned()),
            Err(e) => Err(format!("Jammy couldn't add the run to the job's chat: {e}")),
        };
        let (status, content, error, outputs) = match log {
            Ok(log) => outcome(log).await,
            Err(e) => ("error", String::new(), Some(e), None),
        };
        {
            let conn = self.store.conn();
            let _ = conn.execute(
                "UPDATE runs SET finished = ?2, status = ?3, content = ?4, error = ?5, outputs = ?6 WHERE id = ?1",
                params![run_id, now(), status, cut_to_limit(content), error, outputs],
            );
            let _ = conn.execute("UPDATE jobs SET last_status = ?3 WHERE id = ?1 AND last_run_id = ?2", params![job.id, run_id, status]);
            let _ = conn.execute(
                "DELETE FROM runs WHERE job_id = ?1 AND id NOT IN (SELECT id FROM runs WHERE job_id = ?1 ORDER BY started DESC, id LIMIT ?2)",
                params![job.id, KEEP_RUNS],
            );
        }
        self.running.lock().unwrap().remove(&job.id);
    }

    fn tick(self: &Arc<Self>, at: i64) {
        if self.workspace.is_none() {
            return;
        }
        let due: Vec<Job> = match self.all() {
            Ok(jobs) => jobs.into_iter().filter(|j| j.enabled && j.next_run.is_some_and(|next| next <= at)).collect(),
            Err(e) => {
                eprintln!("jammy: can't read the jobs: {e}");
                return;
            }
        };
        for job in due {
            let next = if job.once { None } else { next_after(&job.schedule, &job.timezone, at).ok() };
            let _ = self.store.conn().execute(
                "UPDATE jobs SET next_run = ?2, enabled = ?3 WHERE id = ?1",
                params![job.id, next, next.is_some()],
            );
            let _ = self.start(job);
        }
    }

    fn stop(&self, id: &str) -> bool {
        let run = self.running.lock().unwrap().get(id).cloned();
        run.is_some_and(|run| self.replies.stop(&run))
    }
}

pub fn run_scheduler(jobs: Arc<Jobs>) {
    tokio::spawn(async move {
        let mut ticks = interval(TICK);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            ticks.tick().await;
            jobs.tick(now());
        }
    });
}

pub(crate) type JsonResponse = (Status, RawJson<String>);

pub(crate) fn reply(status: Status, value: Value) -> JsonResponse {
    (status, RawJson(value.to_string()))
}

pub(crate) fn fail(status: Status, message: impl Into<String>) -> JsonResponse {
    reply(status, json!({ "error": message.into() }))
}

fn broken(error: impl std::fmt::Display) -> JsonResponse {
    fail(Status::InternalServerError, format!("The jobs database failed: {error}"))
}

fn jobs_of(state: &State<Option<Arc<Jobs>>>) -> Result<&Arc<Jobs>, JsonResponse> {
    state.inner().as_ref().ok_or_else(|| {
        fail(Status::ServiceUnavailable, "Scheduled jobs are off. Set JAMMY_DATA_DIR to a folder Jammy can write to (the Docker image does) and restart.")
    })
}

fn job_of(jobs: &Jobs, id: &str) -> Result<Job, JsonResponse> {
    if !valid_token(id) {
        return Err(fail(Status::NotFound, "No such job."));
    }
    jobs.get(id).map_err(broken)?.ok_or_else(|| fail(Status::NotFound, "No such job."))
}

pub(crate) async fn json_body(data: Data<'_>) -> Result<Value, JsonResponse> {
    let bytes = data.open(64.kibibytes()).into_bytes().await.map_err(|_| fail(Status::BadRequest, "Unreadable request."))?;
    if !bytes.is_complete() {
        return Err(fail(Status::PayloadTooLarge, "Request too large."));
    }
    serde_json::from_slice(&bytes).map_err(|_| fail(Status::BadRequest, "The request must be JSON."))
}

pub struct Access;

#[rocket::async_trait]
impl<'r> FromRequest<'r> for Access {
    type Error = ();

    async fn from_request(req: &'r Request<'_>) -> Outcome<Self, ()> {
        if !req.uri().path().as_str().starts_with("/internal/") {
            return Outcome::Success(Self);
        }
        let workspace = req.rocket().state::<Option<Arc<Workspace>>>().and_then(Option::as_ref);
        match (workspace, req.headers().get_one("Authorization")) {
            (Some(workspace), Some(header)) if workspace.accepts(header) => Outcome::Success(Self),
            _ => Outcome::Error((Status::Unauthorized, ())),
        }
    }
}

type Handled = Result<JsonResponse, JsonResponse>;

#[get("/")]
pub fn list(_access: Access, jobs: &State<Option<Arc<Jobs>>>) -> Handled {
    let jobs = jobs_of(jobs)?;
    let all = jobs.all().map_err(broken)?;
    let views: Vec<Value> = all.iter().map(|job| jobs.view(job)).collect();
    Ok(reply(Status::Ok, json!({ "timezone": jobs.zone.to_string(), "jobs": views })))
}

#[post("/", data = "<data>")]
pub async fn create(_access: Access, data: Data<'_>, jobs: &State<Option<Arc<Jobs>>>) -> Handled {
    let jobs = jobs_of(jobs)?;
    let body = json_body(data).await?;
    let job = jobs.create(&body).map_err(|message| fail(Status::BadRequest, message))?;
    Ok(reply(Status::Created, jobs.view(&job)))
}

#[patch("/<id>", data = "<data>")]
pub async fn update(_access: Access, id: &str, data: Data<'_>, jobs: &State<Option<Arc<Jobs>>>) -> Handled {
    let jobs = jobs_of(jobs)?;
    let job = job_of(jobs, id)?;
    let body = json_body(data).await?;
    let updated = jobs.update(&job, &body).map_err(|message| fail(Status::BadRequest, message))?;
    Ok(reply(Status::Ok, jobs.view(&updated)))
}

#[delete("/<id>")]
pub fn remove(_access: Access, id: &str, jobs: &State<Option<Arc<Jobs>>>) -> Handled {
    let jobs = jobs_of(jobs)?;
    job_of(jobs, id)?;
    jobs.stop(id);
    jobs.store.conn().execute("DELETE FROM jobs WHERE id = ?1", [id]).map_err(broken)?;
    Ok((Status::NoContent, RawJson(String::new())))
}

#[post("/<id>/run")]
pub fn run_now(_access: Access, id: &str, jobs: &State<Option<Arc<Jobs>>>) -> Handled {
    let jobs = jobs_of(jobs)?;
    let job = job_of(jobs, id)?;
    match jobs.start(job) {
        Ok(run) => Ok(reply(Status::Accepted, json!({ "run_id": run }))),
        Err(Refused::Busy) => Err(fail(Status::Conflict, "This job is already running.")),
        Err(Refused::NoBackend) => {
            Err(fail(Status::ServiceUnavailable, "No backend is configured, so Jammy has nothing to run the job with."))
        }
    }
}

#[post("/<id>/stop")]
pub fn stop(_access: Access, id: &str, jobs: &State<Option<Arc<Jobs>>>) -> Handled {
    let jobs = jobs_of(jobs)?;
    job_of(jobs, id)?;
    if !jobs.stop(id) {
        return Err(fail(Status::Conflict, "This job isn't running."));
    }
    Ok((Status::NoContent, RawJson(String::new())))
}

fn run_json(row: &Row, with_content: bool) -> rusqlite::Result<Value> {
    let outputs: Option<String> = row.get(6)?;
    let mut run = json!({
        "id": row.get::<_, String>(0)?, "chat_id": row.get::<_, Option<String>>(7)?, "started": row.get::<_, i64>(1)?, "finished": row.get::<_, Option<i64>>(2)?,
        "status": row.get::<_, String>(3)?, "error": row.get::<_, Option<String>>(5)?,
        "outputs": outputs.and_then(|o| serde_json::from_str::<Value>(&o).ok()),
    });
    if with_content {
        run["content"] = json!(row.get::<_, String>(4)?);
    }
    Ok(run)
}

const RUN_COLUMNS: &str = "id, started, finished, status, content, error, outputs, chat_id";

#[get("/<id>/runs")]
pub fn runs(_access: Access, id: &str, jobs: &State<Option<Arc<Jobs>>>) -> Handled {
    let jobs = jobs_of(jobs)?;
    job_of(jobs, id)?;
    let conn = jobs.store.conn();
    let runs = conn
        .prepare(&format!("SELECT {RUN_COLUMNS} FROM runs WHERE job_id = ?1 ORDER BY started DESC, id LIMIT {KEEP_RUNS}"))
        .and_then(|mut statement| statement.query_map([id], |row| run_json(row, false))?.collect::<rusqlite::Result<Vec<_>>>())
        .map_err(broken)?;
    Ok(reply(Status::Ok, json!({ "runs": runs })))
}

#[get("/<id>/runs/<run>")]
pub fn run_detail(_access: Access, id: &str, run: &str, jobs: &State<Option<Arc<Jobs>>>) -> Handled {
    let jobs = jobs_of(jobs)?;
    let job = job_of(jobs, id)?;
    if !valid_token(run) {
        return Err(fail(Status::NotFound, "No such run."));
    }
    let found = jobs
        .store
        .conn()
        .query_row(&format!("SELECT {RUN_COLUMNS} FROM runs WHERE id = ?1 AND job_id = ?2"), params![run, id], |row| run_json(row, true))
        .optional()
        .map_err(broken)?;
    let mut detail = found.ok_or_else(|| fail(Status::NotFound, "No such run."))?;
    detail["job"] = json!({ "name": job.name, "prompt": job.prompt });
    Ok(reply(Status::Ok, detail))
}

#[cfg(test)]
mod tests;
