use super::chats;
use super::replies::escape_html;
use super::store::Store;
use super::workspace::{is_keepalive, take_event_block, Workspace};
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
    sync::Notify,
    time::{interval, timeout, MissedTickBehavior},
};
use rocket::State;
use rusqlite::{params, OptionalExtension, Row};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const KEEP_RUNS: i64 = 20;
const MAX_CONTENT: usize = 200 * 1024;
const RUN_LIMIT: Duration = Duration::from_secs(3600);
const TICK: Duration = Duration::from_secs(10);

fn thinking_profile(level: &str) -> Option<(&'static str, &'static str)> {
    Some(match level {
        "quick" => ("Thinking profile: Quick. Answer directly and briefly. Skip preamble and caveats unless they change the answer.", "low"),
        "deep" => ("Thinking profile: Balanced. Reason step by step before answering. Consider edge cases and say what you're unsure about.", "high"),
        "critical" => ("Thinking profile: Smart. Think as hard as you can. Question assumptions and look for failure modes and counterarguments. Before you answer, check your work and be honest about anything you couldn't verify.", "ultra"),
        _ => return None,
    })
}

pub struct Job {
    id: String,
    name: String,
    schedule: String,
    timezone: String,
    prompt: String,
    level: String,
    once: bool,
    enabled: bool,
    next_run: Option<i64>,
    created: i64,
    last_run: Option<i64>,
    last_status: Option<String>,
    last_run_id: Option<String>,
    chat_id: Option<String>,
}

const COLUMNS: &str = "id, name, schedule, timezone, prompt, level, once, enabled, next_run, created, last_run, last_status, last_run_id, chat_id";

fn job_from(row: &Row) -> rusqlite::Result<Job> {
    Ok(Job {
        id: row.get(0)?,
        name: row.get(1)?,
        schedule: row.get(2)?,
        timezone: row.get(3)?,
        prompt: row.get(4)?,
        level: row.get(5)?,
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
    level: String,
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

fn read_fields(body: &Value, old: Option<&Job>, default_zone: &str) -> Result<Fields, String> {
    if !body.is_object() {
        return Err("The request must be a JSON object.".into());
    }
    let fields = Fields {
        name: text_field(body, "name", old.map(|j| j.name.as_str()), 80, true)?,
        schedule: text_field(body, "schedule", old.map(|j| j.schedule.as_str()), 100, true)?,
        timezone: text_field(body, "timezone", Some(old.map_or(default_zone, |j| j.timezone.as_str())), 64, true)?,
        prompt: text_field(body, "prompt", old.map(|j| j.prompt.as_str()), 8000, false)?,
        level: text_field(body, "level", Some(old.map_or("quick", |j| j.level.as_str())), 16, true)?,
        once: flag(body, "once", old.is_some_and(|j| j.once))?,
        enabled: flag(body, "enabled", old.is_none_or(|j| j.enabled))?,
    };
    if thinking_profile(&fields.level).is_none() {
        return Err("level must be quick, deep or critical.".into());
    }
    next_after(&fields.schedule, &fields.timezone, 0).map(drop)?;
    Ok(fields)
}

#[derive(Default)]
struct Collected {
    content: String,
    error: Option<String>,
}

fn apply_event(block: &str, got: &mut Collected) -> bool {
    let Some((event, data)) = block.split_once('\n') else { return false };
    let data: Value = data.strip_prefix("data: ").and_then(|d| serde_json::from_str(d).ok()).unwrap_or(Value::Null);
    match event {
        "event: text" => got.content.push_str(data["delta"].as_str().unwrap_or_default()),
        "event: tool.start" => {
            let tool = data["tool"].as_str().unwrap_or("tool");
            let label = data["label"].as_str().filter(|l| !l.is_empty()).map(|l| format!(": {l}")).unwrap_or_default();
            let emoji = data["emoji"].as_str().unwrap_or("🔧");
            got.content.push_str(&format!("\n`{emoji} {tool}{label}`\n"));
        }
        "event: error" => {
            got.error = Some(data["message"].as_str().unwrap_or("The workspace returned an invalid error event.").to_owned());
            return true;
        }
        "event: done" => return true,
        _ => {}
    }
    false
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

async fn collect(workspace: &Workspace, body: Vec<u8>, got: &mut Collected) {
    let mut response = match workspace.reply(body).await {
        Ok(response) => response,
        Err(e) => {
            got.error = Some(format!("Jammy can't reach the workspace container: {e}"));
            return;
        }
    };
    if !response.status().is_success() {
        let status = response.status().as_u16();
        let text = response.text().await.unwrap_or_default();
        got.error = Some(format!("The workspace returned {status}: {}", text.chars().take(400).collect::<String>()));
        return;
    }
    let mut buffer: Vec<u8> = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => buffer.extend_from_slice(&chunk),
            Ok(None) => {
                got.error = Some("The workspace ended the run before it finished.".into());
                return;
            }
            Err(e) => {
                got.error = Some(format!("Jammy lost the workspace container: {e}"));
                return;
            }
        }
        while let Some(block) = take_event_block(&mut buffer) {
            if !is_keepalive(&block) && apply_event(&block, got) {
                return;
            }
        }
    }
}

fn request_body(job: &Job, run_id: &str) -> Vec<u8> {
    let (profile, effort) = thinking_profile(&job.level).unwrap_or_default();
    let system = format!(
        "This is the scheduled job \"{}\", started by Jammy's scheduler, not by a person typing. It runs unattended: nobody can answer questions or approve anything, so don't ask any; make sensible choices and say which you made. Finish with a short report of what you did and found, written for someone who reads it later.\n{profile}",
        job.name
    );
    json!({
        "chat_id": run_id,
        "job": true,
        "messages": [{ "role": "system", "content": system }, { "role": "user", "content": job.prompt }],
        "stream": true,
        "reasoning_effort": effort,
    })
    .to_string()
    .into_bytes()
}

#[derive(Debug, PartialEq)]
pub enum Refused {
    Busy,
    NoBackend,
}

pub struct Jobs {
    store: Arc<Store>,
    workspace: Option<Arc<Workspace>>,
    outputs: Option<Arc<Outputs>>,
    zone: Tz,
    running: Mutex<HashMap<String, Arc<Notify>>>,
}

impl Jobs {
    pub fn new(store: impl Into<Arc<Store>>, workspace: Option<Arc<Workspace>>, outputs: Option<Arc<Outputs>>, zone: Tz) -> Arc<Self> {
        let store = store.into();
        let conn = store.conn();
        let cut = "UPDATE runs SET status = 'error', finished = ?1, error = 'Jammy restarted during this run.' WHERE status = 'running'";
        conn.execute(cut, [now()]).expect("the runs table exists");
        conn.execute("UPDATE jobs SET last_status = 'error' WHERE last_status = 'running'", []).expect("the jobs table exists");
        drop(conn);
        Arc::new(Self { store, workspace, outputs, zone, running: Mutex::default() })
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

    fn is_running(&self, id: &str) -> bool {
        self.running.lock().unwrap().contains_key(id)
    }

    fn view(&self, job: &Job) -> Value {
        json!({
            "id": job.id, "name": job.name, "schedule": job.schedule, "timezone": job.timezone, "prompt": job.prompt,
            "level": job.level, "once": job.once, "enabled": job.enabled, "next_run": job.next_run, "created": job.created,
            "last_run": job.last_run, "last_status": job.last_status, "last_run_id": job.last_run_id, "chat_id": job.chat_id,
            "running": self.is_running(&job.id),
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
                params![id, fields.name, fields.schedule, fields.timezone, fields.prompt, fields.level, fields.once, fields.enabled, next, now()],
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
                params![old.id, fields.name, fields.schedule, fields.timezone, fields.prompt, fields.level, fields.once, fields.enabled, next],
            )
            .map_err(|e| e.to_string())?;
        self.get(&old.id).map_err(|e| e.to_string())?.ok_or_else(|| "The job vanished.".into())
    }

    pub fn start(self: &Arc<Self>, job: Job) -> Result<String, Refused> {
        if self.workspace.is_none() {
            return Err(Refused::NoBackend);
        }
        let stop = Arc::new(Notify::new());
        {
            let mut running = self.running.lock().unwrap();
            if running.contains_key(&job.id) {
                return Err(Refused::Busy);
            }
            running.insert(job.id.clone(), stop.clone());
        }
        let run_id = random_id();
        let started = now();
        {
            let conn = self.store.conn();
            let _ = conn.execute("INSERT INTO runs (id, job_id, started, status) VALUES (?1, ?2, ?3, 'running')", params![run_id, job.id, started]);
            let _ = conn.execute(
                "UPDATE jobs SET last_run = ?2, last_status = 'running', last_run_id = ?3 WHERE id = ?1",
                params![job.id, started, run_id],
            );
        }
        tokio::spawn(self.clone().execute(job, run_id.clone(), started, stop));
        Ok(run_id)
    }

    async fn execute(self: Arc<Self>, job: Job, run_id: String, started: i64, stop: Arc<Notify>) {
        enum Ended {
            Stopped,
            Finished,
            TimedOut,
        }
        let mut got = Collected::default();
        let mut body = request_body(&job, &run_id);
        let mut output_id = None;
        if let Some((id, prepared)) = self.outputs.as_ref().and_then(|files| files.prepare(&body)) {
            output_id = Some(id);
            body = prepared;
        }
        let workspace = self.workspace.clone().expect("start checks for a backend");
        let ended = tokio::select! {
            biased;
            _ = stop.notified() => Ended::Stopped,
            result = timeout(RUN_LIMIT, collect(&workspace, body, &mut got)) => if result.is_ok() { Ended::Finished } else { Ended::TimedOut },
        };
        let status = match ended {
            Ended::Stopped => "stopped",
            Ended::TimedOut => {
                got.error = Some("The run reached Jammy's one-hour time limit.".into());
                "error"
            }
            Ended::Finished if got.error.is_some() => "error",
            Ended::Finished => "ok",
        };
        let mut outputs = None;
        if status == "ok" {
            if let (Some(files), Some(id)) = (self.outputs.clone(), output_id) {
                outputs = tokio::task::spawn_blocking(move || files.manifest(&id)).await.ok().flatten().map(|m| m.to_string());
            }
        }
        let content = cut_to_limit(got.content);
        let finished = now();
        if let Err(e) = self.write_chat(&job, &run_id, started, finished, status, &content, got.error.as_deref(), outputs.as_deref()) {
            eprintln!("jammy: can't add the run of job {} to its chat: {e}", job.name);
        }
        {
            let conn = self.store.conn();
            let _ = conn.execute(
                "UPDATE runs SET finished = ?2, status = ?3, content = ?4, error = ?5, outputs = ?6 WHERE id = ?1",
                params![run_id, finished, status, content, got.error, outputs],
            );
            let _ = conn.execute("UPDATE jobs SET last_status = ?3 WHERE id = ?1 AND last_run_id = ?2", params![job.id, run_id, status]);
            let _ = conn.execute(
                "DELETE FROM runs WHERE job_id = ?1 AND id NOT IN (SELECT id FROM runs WHERE job_id = ?1 ORDER BY started DESC, id LIMIT ?2)",
                params![job.id, KEEP_RUNS],
            );
        }
        self.running.lock().unwrap().remove(&job.id);
    }

    /// Add the run (its prompt and what came back) to the end of the job's chat, so it shows in History. The chat is
    /// made on the first run, and again if someone deleted it.
    #[allow(clippy::too_many_arguments)]
    fn write_chat(
        &self,
        job: &Job,
        run_id: &str,
        started: i64,
        finished: i64,
        status: &str,
        content: &str,
        error: Option<&str>,
        outputs: Option<&str>,
    ) -> Result<String, String> {
        let at = started * 1000;
        let mut answer = json!({ "id": random_id(), "role": "assistant", "content": content, "t": at, "tt": [], "ms": (finished - started) * 1000 });
        match status {
            "stopped" => answer["stopped"] = json!(true),
            "error" => answer["error"] = json!(format!("<b>The scheduled run failed.</b> {}", escape_html(error.unwrap_or_default()))),
            _ => {}
        }
        if let Some(outputs) = outputs.and_then(|o| serde_json::from_str::<Value>(o).ok()) {
            answer["outputs"] = outputs;
        }
        let question = json!({ "id": random_id(), "role": "user", "content": job.prompt, "t": at });
        let mut conn = self.store.conn();
        let current: Option<String> = conn
            .query_row("SELECT chat_id FROM jobs WHERE id = ?1", [&job.id], |r| r.get(0))
            .optional()
            .map_err(|e| e.to_string())?
            .flatten();
        let chat_id = chats::append(&mut conn, current.as_deref(), &job.name, "scheduled", &[question, answer]).map_err(|e| format!("{e:?}"))?;
        conn.execute("UPDATE jobs SET chat_id = ?2 WHERE id = ?1", params![job.id, chat_id]).map_err(|e| e.to_string())?;
        conn.execute("UPDATE runs SET chat_id = ?2 WHERE id = ?1", params![run_id, chat_id]).map_err(|e| e.to_string())?;
        Ok(chat_id)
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
        match self.running.lock().unwrap().get(id) {
            Some(stop) => {
                stop.notify_one();
                true
            }
            None => false,
        }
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
