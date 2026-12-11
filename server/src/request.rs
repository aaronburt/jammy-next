//! Builds the model request for a reply from a stored chat: the system prompt (persona, effort line, question
//! cards), the earlier turns as text, attachments as parts and `@` chat transcripts. The page used to do this in
//! `reply.js`; the server does it now so scheduled jobs and other places with no page can build the same request.

use super::chats;
use super::commands;
use super::jobs::{fail, reply, JsonResponse};
use rocket::data::{Data, ToByteUnit};
use rocket::http::Status;
use rocket::State;
use regex::Regex;
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

pub const DEFAULT_PERSONA: &str = "You are Jammy, a warm, quick-witted assistant. You talk like a friendly collaborator: casual, upbeat and direct, never at the expense of being useful. Keep answers tight: short answers stay conversational, and longer ones get structure so they are easy to scan. When you use tools, say briefly what you found. If something fails, say so plainly and suggest the next move.";
/// Earlier defaults. A saved persona that is one of these gets the current default instead.
const PREVIOUS_PERSONAS: &[&str] = &[
    "You are Jammy, a warm, quick-witted assistant. You talk like a friendly collaborator: casual, upbeat and direct, never at the expense of being useful. Keep answers tight. Write in plain prose with light formatting: short paragraphs, and a list or code block only when it helps. Avoid emoji, headings and tables unless asked or the content is truly tabular. When you use tools, say briefly what you found. If something fails, say so plainly and suggest the next move.",
    "You are Jammy, a warm, quick-witted assistant. You talk like a friendly collaborator: casual, upbeat and direct, never at the expense of being useful. Keep answers tight. Use Markdown when it helps (lists, code blocks, tables). When you use tools, say briefly what you found. If something fails, say so plainly and suggest the next move.",
];

const QUESTION_FENCE: &str = "```jammy-question";
const QUESTION_PROMPT: &str = "Only when you cannot go on without the user choosing between two to four distinct options, end the reply with a question card in this fenced format:\n```jammy-question\n{\"question\":\"Which format would you prefer?\",\"options\":[\"Markdown\",\"Plain text\"],\"recommended\":\"Markdown\"}\n```\nMake each option a short answer the user could send; add recommended only for a sensible default. Put the question once, inside the block. For anything else, including open questions, missing information and offers of follow-up, write ordinary text and do not mention question cards.";
const STEER_NOTE: &str = "[I sent this while you were still working, so I interrupted you. Take it into account and carry on with the task.]\n\n";
/// Inline attachments sent with one request, counted as the model will see them (images as base64, text as UTF-16).
const ATTACHMENT_BUDGET: f64 = 12.0 * 1024.0 * 1024.0;
const PROMPT_REF_KINDS: &[&str] = &["chat", "image", "file", "upload", "quote"];

/// The reasoning efforts a reply can ask for; LiteLLM drops the setting for models it knows can't reason.
pub const EFFORTS: &[&str] = &["low", "medium", "high"];
/// The effort sent when the person leaves effort on Auto.
pub const AUTO_EFFORT: &str = "medium";

/// Reads an effort: `low`, `medium` or `high`, or `auto` (or empty) for `Some(None)`. The thinking levels that came
/// before (`quick`, `deep`, `critical`) still read as low, medium and high, so old jobs, settings and callers keep
/// working. `None` when it is none of these.
pub fn parse_effort(value: &str) -> Option<Option<&'static str>> {
    Some(match value.trim().to_ascii_lowercase().as_str() {
        "" | "auto" => None,
        "low" | "quick" => Some("low"),
        "medium" | "deep" => Some("medium"),
        "high" | "critical" => Some("high"),
        _ => return None,
    })
}

/// The system prompt line for an effort the person picked. Auto adds none.
fn effort_line(effort: Option<&str>) -> Option<&'static str> {
    Some(match effort? {
        "low" => "Effort: low. Answer directly and briefly. Skip preamble and caveats unless they change the answer.",
        "medium" => "Effort: medium. Reason step by step before answering. Consider edge cases and say what you're unsure about.",
        "high" => "Effort: high. Think as hard as you can. Question assumptions and look for failure modes and counterarguments. Before you answer, check your work: re-verify every fact, calculation, command and line of code, test your conclusion against the strongest objection, and fix anything that doesn't hold up. Be honest about weak spots and anything you couldn't verify.",
        _ => return None,
    })
}

/// The `reasoning_effort` to send, and the system prompt line that goes with it.
pub fn effort(chosen: Option<&str>) -> (&'static str, Option<&'static str>) {
    let picked = chosen.and_then(|c| EFFORTS.iter().find(|e| **e == c).copied());
    (picked.unwrap_or(AUTO_EFFORT), effort_line(picked))
}

/// Settings → Personality, kept on the server so every device and every reply uses the same persona.
#[derive(Clone, Debug, PartialEq)]
pub struct Persona {
    pub on: bool,
    pub prompt: String,
    pub name: String,
}

impl Default for Persona {
    fn default() -> Self {
        Self { on: true, prompt: DEFAULT_PERSONA.into(), name: String::new() }
    }
}

impl Persona {
    fn from_value(value: &Value) -> Self {
        let mut persona = Self::default();
        if let Some(on) = value["persona"].as_bool() {
            persona.on = on;
        }
        if let Some(prompt) = value["prompt"].as_str().filter(|p| !p.trim().is_empty() && !PREVIOUS_PERSONAS.contains(&p.trim())) {
            persona.prompt = prompt.chars().take(20_000).collect();
        }
        if let Some(name) = value["name"].as_str() {
            persona.name = name.trim().chars().take(100).collect();
        }
        persona
    }

    fn to_value(&self) -> Value {
        json!({ "persona": self.on, "prompt": self.prompt, "name": self.name })
    }

    /// The saved persona, or the default if none was saved.
    pub fn load(conn: &Connection) -> rusqlite::Result<Option<Self>> {
        let saved: Option<String> = conn.query_row("SELECT value FROM settings WHERE key = 'persona'", [], |r| r.get(0)).optional()?;
        Ok(saved.and_then(|s| serde_json::from_str::<Value>(&s).ok()).map(|v| Self::from_value(&v)))
    }

    fn save(&self, conn: &Connection) -> rusqlite::Result<()> {
        conn.execute(
            "INSERT INTO settings (key, value) VALUES ('persona', ?1) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [self.to_value().to_string()],
        )?;
        Ok(())
    }

    fn system(&self, effort: Option<&str>) -> String {
        let mut sys = if self.on { self.prompt.trim().to_owned() } else { String::new() };
        if !sys.is_empty() && !self.name.is_empty() {
            sys.push_str(&format!("\nThe person you're talking to is called {}.", self.name));
        }
        if let Some(line) = effort_line(effort) {
            if !sys.is_empty() {
                sys.push('\n');
            }
            sys.push_str(line);
        }
        if !sys.is_empty() {
            sys.push_str("\n\n");
        }
        sys + QUESTION_PROMPT
    }
}

/// The full `/reply` body for the assistant message `message_id` of a stored chat: every message before it is the
/// history. Errors are written for the person.
/// `effort` is the person's reasoning-effort pick (`low`, `medium` or `high`); `None` is Auto.
pub fn build(conn: &Connection, chat_id: &str, message_id: &str, model: Option<&str>, effort: Option<&str>) -> Result<Value, String> {
    let chat = chats::load(conn, chat_id).map_err(|e| format!("The chat database failed: {e}"))?.ok_or("This chat isn't saved on the server yet.")?;
    let messages = chat["messages"].as_array().map(Vec::as_slice).unwrap_or_default();
    let at = messages
        .iter()
        .position(|m| m["id"] == message_id && m["role"] == "assistant")
        .ok_or("This reply's message isn't saved on the server yet.")?;
    let persona = Persona::load(conn).map_err(|e| format!("The settings database failed: {e}"))?.unwrap_or_default();
    let read = |key: &str| chats::get_attachment(conn, key);
    let mut out = vec![json!({ "role": "system", "content": persona.system(effort) })];
    out.extend(history(&messages[..at], read)?);
    let mut body = json!({
        "chat_id": chat_id,
        "message_id": message_id,
        "messages": out,
        "stream": true,
        "reasoning_effort": self::effort(effort.or_else(|| chat_effort(&messages[..at]))).0,
    });
    if effort.is_none() {
        // Auto: on a routed first reply the router names the effort, and later replies keep the highest one the
        // router or the agent chose (see `chat_effort`).
        body["effort_auto"] = json!(true);
    }
    if let Some(model) = model.map(str::trim).filter(|m| !m.is_empty()) {
        body["model"] = json!(model);
    } else if let Some((routed, route)) = routed_model(&messages[..at]) {
        body["model"] = json!(routed);
        // The router may move the chat up from its route (never down); see ../workspace/sidecar/router.py.
        body["reroute"] = json!({ "route": route });
    } else if !messages[..at].iter().any(|m| m["role"] == "assistant") {
        body["route"] = json!(true);
    }
    Ok(body)
}

/// The model the workspace's router picked for this chat (`routed.model` on its latest reply that has one), so a chat
/// stays on one model and keeps the provider's prompt cache. A chat with no route yet is routed on its first reply
/// only (`route: true`); later replies of a chat that started without one keep MODEL_NAME. A model the person picked
/// in the page always wins. With it comes the chat's route (`None` when the router fell back to MODEL_NAME), which a
/// later check may move up.
fn routed_model(earlier: &[Value]) -> Option<(&str, Option<&str>)> {
    earlier.iter().rev().filter(|m| m["role"] == "assistant").find_map(|m| {
        let model = m["routed"]["model"].as_str().map(str::trim).filter(|m| !m.is_empty() && m.len() <= 200)?;
        Some((model, m["routed"]["route"].as_str()))
    })
}

/// The chat's effort while the person leaves effort on Auto: the highest the router named (`routed.effort`) or the
/// agent raised itself to (`raised[].to`) on any earlier reply. Both only go up, so the highest is the latest.
fn chat_effort(earlier: &[Value]) -> Option<&'static str> {
    let known = |v: &Value| v.as_str().and_then(|e| EFFORTS.iter().position(|x| *x == e));
    earlier
        .iter()
        .filter(|m| m["role"] == "assistant")
        .flat_map(|m| {
            let raised = m["raised"].as_array().into_iter().flatten().filter_map(|r| known(&r["to"]));
            known(&m["routed"]["effort"]).into_iter().chain(raised)
        })
        .max()
        .map(|i| EFFORTS[i])
}

/// How many earlier messages of a job's chat (two per run) go with the next run.
const JOB_HISTORY: usize = 40;

/// The messages for a scheduled run: its system prompt, the latest earlier runs from the job's chat, then the prompt.
pub fn for_job(conn: &Connection, chat_id: Option<&str>, system: &str, prompt: &str) -> Vec<Value> {
    let chat = chat_id.and_then(|id| chats::load(conn, id).ok().flatten());
    let mut messages: Vec<Value> = chat.and_then(|c| c["messages"].as_array().cloned()).unwrap_or_default();
    messages.drain(..messages.len().saturating_sub(JOB_HISTORY));
    messages.push(json!({ "role": "user", "content": prompt }));
    let read = |key: &str| chats::get_attachment(conn, key);
    let turns = history(&messages, read).unwrap_or_else(|_| vec![json!({ "role": "user", "content": prompt })]);
    std::iter::once(json!({ "role": "system", "content": system })).chain(turns).collect()
}

/// The turns of a chat as model messages: user messages with their attachments, and the text of the replies.
/// `read` fetches an inline attachment by key (`None` if the server no longer has it).
pub fn history(messages: &[Value], read: impl Fn(&str) -> rusqlite::Result<Option<String>>) -> Result<Vec<Value>, String> {
    let uploads = select_uploads(messages, read)?;
    let mut out: Vec<Value> = Vec::new();
    let (mut in_user, mut noted) = (false, false);
    for m in messages {
        if m["role"] == "user" {
            let steer = m["steer"].as_bool().unwrap_or(false);
            let note = if steer && !noted { STEER_NOTE } else { "" };
            if steer {
                noted = true;
            }
            // A slash command the agent carries out is sent as its instruction; the chat keeps what was typed.
            let typed = m["content"].as_str().unwrap_or_default();
            let said = commands::expand(typed);
            let text = format!("{}{note}{}{}", if in_user { "\n\n" } else { "" }, ref_prefix(m, &uploads), said.as_deref().unwrap_or(typed));
            let images: Vec<Value> = refs(m)
                .filter(|r| r["kind"] == "image")
                .filter_map(|r| uploads.get(r["key"].as_str()?))
                .map(|url| json!({ "type": "image_url", "image_url": { "url": url } }))
                .collect();
            let content = if images.is_empty() { json!(text) } else { Value::Array([vec![text_part(&text)], images].concat()) };
            match out.last_mut() {
                Some(turn) if in_user => turn["content"] = merge(turn["content"].take(), content),
                _ => out.push(json!({ "role": "user", "content": content })),
            }
            in_user = true;
        } else {
            let mut parts = vec![strip_tools(m["content"].as_str().unwrap_or_default())];
            parts.extend(shell_updates(m).into_iter().map(|(id, text)| format!("Background job {id} update:\n{text}")));
            let content = parts.into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join("\n\n");
            if !content.is_empty() {
                out.push(json!({ "role": "assistant", "content": content }));
                in_user = false;
                noted = false;
            }
        }
    }
    Ok(out)
}

fn text_part(text: &str) -> Value {
    json!({ "type": "text", "text": text })
}

fn merge(before: Value, after: Value) -> Value {
    let parts = |v: Value| match v {
        Value::String(s) => vec![text_part(&s)],
        Value::Array(parts) => parts,
        _ => vec![],
    };
    match (before, after) {
        (Value::String(a), Value::String(b)) => Value::String(a + &b),
        (a, b) => Value::Array([parts(a), parts(b)].concat()),
    }
}

fn refs(m: &Value) -> impl Iterator<Item = &Value> {
    m["refs"].as_array().into_iter().flatten()
}

fn is_inline(r: &Value) -> bool {
    r["kind"] == "file" || r["kind"] == "image"
}

/// The inline attachments of some messages, one per key, in first-seen order with the last copy of each.
fn chat_files(messages: &[Value]) -> Vec<&Value> {
    let mut order: Vec<&str> = Vec::new();
    let mut by_key: HashMap<&str, &Value> = HashMap::new();
    for r in messages.iter().flat_map(refs).filter(|r| is_inline(r)) {
        let key = r["key"].as_str().unwrap_or_default();
        if by_key.insert(key, r).is_none() {
            order.push(key);
        }
    }
    order.into_iter().map(|k| by_key[k]).collect()
}

fn strip_text(m: &Value) -> bool {
    !strip_tools(m["content"].as_str().unwrap_or_default()).is_empty()
}

/// Pick the inline attachments that fit in one request: all of the last turn's, then the newest older ones that fit.
fn select_uploads(messages: &[Value], read: impl Fn(&str) -> rusqlite::Result<Option<String>>) -> Result<HashMap<String, String>, String> {
    let Some(last_user) = messages.iter().rposition(|m| m["role"] == "user") else { return Ok(HashMap::new()) };
    let turn_start = messages[..last_user].iter().rposition(|m| m["role"] == "assistant" && strip_text(m)).map_or(0, |i| i + 1);
    let recent = chat_files(&messages[turn_start..=last_user]);
    let current: HashSet<&str> = recent.iter().filter_map(|r| r["key"].as_str()).collect();
    let mut older: Vec<&Value> = chat_files(messages).into_iter().filter(|r| !current.contains(r["key"].as_str().unwrap_or_default())).collect();
    older.reverse();
    let mut available = ATTACHMENT_BUDGET;
    let mut selected = Vec::new();
    for r in recent.into_iter().chain(older) {
        let size = r["size"].as_f64().unwrap_or(f64::NAN);
        let cost = if r["kind"] == "image" { (size * 4.0 / 3.0).ceil() + 32.0 } else { size * 2.0 };
        let key = r["key"].as_str().unwrap_or_default();
        if cost <= available {
            selected.push(key);
            available -= cost;
        } else if current.contains(key) {
            return Err("These queued attachments are too large to send as one turn. Send them in smaller groups.".into());
        }
    }
    let mut uploads = HashMap::new();
    for key in selected {
        let data = if super::valid_token(key) { read(key).map_err(|e| format!("The server couldn't read an attached file: {e}"))? } else { None };
        match data {
            Some(data) => {
                uploads.insert(key.to_owned(), data);
            }
            None if current.contains(key) => return Err("An attachment is missing from the server. Edit the message and attach it again.".into()),
            None => {}
        }
    }
    Ok(uploads)
}

fn size_text(bytes: f64) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    if bytes >= MIB {
        format!("{:.1} MiB", bytes / MIB)
    } else {
        format!("{} KiB", (bytes / 1024.0).ceil().max(1.0))
    }
}

/// `JSON.stringify` of a field, as the page wrote it into the prompt.
fn quoted(v: &Value) -> String {
    if v.is_null() { "undefined".into() } else { v.to_string() }
}

fn text_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "undefined".into(),
        other => other.to_string(),
    }
}

fn ref_prefix(m: &Value, uploads: &HashMap<String, String>) -> String {
    let parts: Vec<String> = refs(m)
        .filter(|r| r["kind"].as_str().is_some_and(|k| PROMPT_REF_KINDS.contains(&k)))
        .map(|r| match r["kind"].as_str().unwrap_or_default() {
            "image" => format!("[Image attachment: {}]", quoted(&r["title"])),
            "quote" => format!(
                "[Quoted reply to use as context]\n{}{}\n[End quote]",
                text_of(&r["ctx"]),
                if r["cut"].as_bool().unwrap_or(false) { "\n[Quote shortened]" } else { "" }
            ),
            "upload" => format!(
                "[File attachment: {}, {}. It is not shown here: it is saved in the workspace at {} (read-only; copy it to change it). Open it with your shell if the request needs it.]",
                quoted(&r["title"]),
                size_text(r["size"].as_f64().unwrap_or(f64::NAN)),
                quoted(&r["path"])
            ),
            "file" => {
                let header = format!("[Text attachment: {}]", quoted(&r["title"]));
                match r["key"].as_str().and_then(|k| uploads.get(k)) {
                    Some(text) => format!("{header}\n{text}\n[End of text attachment]"),
                    None => header,
                }
            }
            _ => format!(
                "[Context: an earlier chat titled \"{}\". Use it as background for my message below; don't answer it.]\n\n{}\n\n[End of that chat.]",
                text_of(&r["title"]),
                text_of(&r["ctx"])
            ),
        })
        .collect();
    if parts.is_empty() { String::new() } else { parts.join("\n\n") + "\n\n" }
}

fn is_private_key(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The background shell jobs a reply started that have an update, in order (`normalizeShellUpdates`).
fn shell_updates(m: &Value) -> Vec<(String, String)> {
    let mut seen = HashSet::new();
    m["shellJobs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|id| is_private_key(id) && seen.insert(*id))
        .take(64)
        .filter_map(|id| {
            let update = m["shellUpdates"][id].as_str().filter(|u| !u.is_empty())?;
            Some((id.to_owned(), js_slice(update, 2000)))
        })
        .collect()
}

/// The first `n` UTF-16 units of `text`, as JavaScript's `slice(0, n)` (without splitting a character).
fn js_slice(text: &str, n: usize) -> String {
    let mut units = 0;
    text.chars().take_while(|c| {
        units += c.len_utf16();
        units <= n
    }).collect()
}

static TOOL_LINE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*`?\s*(\p{Extended_Pictographic}(?:\x{FE0F}|\x{200D}\p{Extended_Pictographic})*)\s*([A-Za-z_][A-Za-z0-9_.\-]*)(?:\s*[:(]\s*(.*?)\)?)?\s*`?\s*$").unwrap()
});
static FENCE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^ {0,3}(`{3,}|~{3,})([^\r\n]*)").unwrap());
static FENCED_QUESTION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)\A```jammy-question[ \t]*\r?\n(.*?)\r?\n```[ \t]*\s*\z").unwrap());

/// A reply's text without its tool lines, and with a question card written out as text (`stripTools`).
pub fn strip_tools(raw: &str) -> String {
    let body = question_body(raw);
    let mut groups: Vec<String> = Vec::new();
    let mut text: Vec<&str> = Vec::new();
    let mut flush = |text: &mut Vec<&str>| {
        let t = text.join("\n");
        if !t.trim().is_empty() {
            groups.push(t);
        }
        text.clear();
    };
    for line in body.split('\n') {
        if line.encode_utf16().count() < 400 && TOOL_LINE.is_match(line) {
            flush(&mut text);
        } else {
            text.push(line);
        }
    }
    flush(&mut text);
    groups.join("\n\n").trim().to_owned()
}

fn in_code_fence(text: &str) -> bool {
    let mut open = "";
    for c in FENCE.captures_iter(text) {
        let (marker, after) = (c.get(1).unwrap().as_str(), c.get(2).unwrap().as_str());
        if open.is_empty() {
            open = marker;
        } else if marker.as_bytes()[0] == open.as_bytes()[0] && marker.len() >= open.len() && after.trim().is_empty() {
            open = "";
        }
    }
    !open.is_empty()
}

struct Question {
    start: usize,
    question: String,
    options: Vec<String>,
    recommended: Option<String>,
}

fn squash(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn parse_question(payload: &str, bare: bool) -> Option<(String, Vec<String>, Option<String>)> {
    let json: Value = serde_json::from_str(payload).ok()?;
    let question = json["question"].as_str().map(squash).unwrap_or_default();
    let options = json["options"].as_array()?;
    if question.is_empty() || question.encode_utf16().count() > 240 || options.len() > 4 {
        return None;
    }
    if bare
        && (!question.ends_with(['?', '؟', '？'])
            || json.as_object()?.keys().any(|k| !["question", "options", "recommended"].contains(&k.as_str()))
            || options.iter().any(|v| !v.is_string()))
    {
        return None;
    }
    let key = |v: &Value| v.as_str().map(squash).unwrap_or_default();
    let mut order: Vec<String> = Vec::new();
    let mut latest: HashMap<String, String> = HashMap::new();
    for v in options.iter().map(key).filter(|v| !v.is_empty() && v.encode_utf16().count() <= 100) {
        let lower = v.to_lowercase();
        if latest.insert(lower.clone(), v).is_none() {
            order.push(lower);
        }
    }
    let options: Vec<String> = order.iter().map(|k| latest[k].clone()).collect();
    let wanted = key(&json["recommended"]).to_lowercase();
    let preferred = if options.len() > 1 { options.iter().find(|v| v.to_lowercase() == wanted).cloned() } else { None };
    Some(match preferred {
        Some(p) => {
            let rest = options.into_iter().filter(|v| *v != p);
            (question, std::iter::once(p.clone()).chain(rest).collect(), Some(p))
        }
        None => (question, options, None),
    })
}

fn fenced_question(raw: &str) -> Option<Question> {
    let start = match raw.rfind(&format!("\n{QUESTION_FENCE}")) {
        Some(offset) => offset + 1,
        None if raw.starts_with(QUESTION_FENCE) => 0,
        None => return None,
    };
    if in_code_fence(&raw[..start]) {
        return None;
    }
    let payload = FENCED_QUESTION.captures(&raw[start..])?.get(1)?.as_str();
    let (question, options, recommended) = parse_question(payload, false)?;
    Some(Question { start, question, options, recommended })
}

/// A bare question card: a JSON object on its own lines at the very end of the reply.
fn bare_question(raw: &str) -> Option<Question> {
    let mut from = raw.len().saturating_sub(8192);
    while !raw.is_char_boundary(from) {
        from += 1;
    }
    let tail = raw[from..].trim_end();
    if !tail.ends_with('}') {
        return None;
    }
    let candidates: Vec<usize> = (0..tail.len())
        .filter(|&i| {
            let at = from + i;
            if !tail.is_char_boundary(i) || (at > 0 && raw.as_bytes()[at - 1] != b'\n') {
                return false;
            }
            let line = &tail[i..];
            let spaces = line.len() - line.trim_start_matches(' ').len();
            if spaces > 3 || !line[spaces..].starts_with('{') {
                return false;
            }
            let after = line[spaces + 1..].trim_start_matches([' ', '\t']);
            after.is_empty() || after.starts_with(['"', '\r', '\n', '\u{2028}', '\u{2029}'])
        })
        .collect();
    candidates.into_iter().rev().find_map(|i| {
        let start = from + i;
        let (question, options, recommended) = parse_question(&tail[i..], true)?;
        (!in_code_fence(&raw[..start])).then_some(Question { start, question, options, recommended })
    })
}

fn question_body(raw: &str) -> String {
    let Some(q) = fenced_question(raw).or_else(|| bare_question(raw)) else { return raw.to_owned() };
    let mut out = raw[..q.start].to_owned() + &q.question;
    if !q.options.is_empty() {
        let lines: Vec<String> = q
            .options
            .iter()
            .enumerate()
            .map(|(i, v)| format!("{}. {v}{}", i + 1, if q.recommended.as_ref() == Some(v) { " (recommended)" } else { "" }))
            .collect();
        out += &format!("\n\n{}", lines.join("\n"));
    }
    out
}

/// The persona settings API: `GET` returns them (with the default prompt and whether any were saved), `PUT` saves them.
#[get("/")]
pub fn read_persona(chats: &State<chats::Chats>) -> Result<JsonResponse, JsonResponse> {
    let store = chats.store()?;
    let saved = Persona::load(&store.conn()).map_err(broken)?;
    let mut view = saved.clone().unwrap_or_default().to_value();
    view["saved"] = json!(saved.is_some());
    view["default"] = json!(DEFAULT_PERSONA);
    Ok(reply(Status::Ok, view))
}

#[put("/", data = "<data>")]
pub async fn write_persona(data: Data<'_>, chats: &State<chats::Chats>) -> Result<JsonResponse, JsonResponse> {
    let store = chats.store()?;
    let bytes = data.open(64.kibibytes()).into_bytes().await.map_err(|_| fail(Status::BadRequest, "Unreadable request."))?;
    if !bytes.is_complete() {
        return Err(fail(Status::PayloadTooLarge, "The persona is too long."));
    }
    let body: Value = serde_json::from_slice(&bytes).map_err(|_| fail(Status::BadRequest, "The request must be JSON."))?;
    if !body.is_object() {
        return Err(fail(Status::BadRequest, "The request must be a JSON object."));
    }
    let persona = Persona::from_value(&body);
    persona.save(&store.conn()).map_err(broken)?;
    let mut view = persona.to_value();
    view["saved"] = json!(true);
    view["default"] = json!(DEFAULT_PERSONA);
    Ok(reply(Status::Ok, view))
}

/// The starred models that the page's model picker shows first. Kept on the server so every device shows the same short list.
const FAVOURITES: &str = "model_favourites";
const MAX_FAVOURITES: usize = 200;

fn load_favourites(conn: &Connection) -> rusqlite::Result<Vec<String>> {
    let saved: Option<String> = conn.query_row("SELECT value FROM settings WHERE key = ?1", [FAVOURITES], |r| r.get(0)).optional()?;
    Ok(saved.and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default())
}

/// `GET /api/models/favourites`: `{"favourites": [...]}`. `PUT` the same shape to replace the list.
#[get("/favourites")]
pub fn read_favourites(chats: &State<chats::Chats>) -> Result<JsonResponse, JsonResponse> {
    let store = chats.store()?;
    let favourites = load_favourites(&store.conn()).map_err(broken)?;
    Ok(reply(Status::Ok, json!({ "favourites": favourites })))
}

#[put("/favourites", data = "<data>")]
pub async fn write_favourites(data: Data<'_>, chats: &State<chats::Chats>) -> Result<JsonResponse, JsonResponse> {
    let store = chats.store()?;
    let bytes = data.open(64.kibibytes()).into_bytes().await.map_err(|_| fail(Status::BadRequest, "Unreadable request."))?;
    if !bytes.is_complete() {
        return Err(fail(Status::PayloadTooLarge, "The list of favourite models is too long."));
    }
    let body: Value = serde_json::from_slice(&bytes).map_err(|_| fail(Status::BadRequest, "The request must be JSON."))?;
    let Some(list) = body["favourites"].as_array() else {
        return Err(fail(Status::BadRequest, "Send {\"favourites\": [model names]}."));
    };
    let mut seen = HashSet::new();
    let favourites: Vec<&str> = list
        .iter()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty() && name.len() <= 200 && seen.insert(*name))
        .take(MAX_FAVOURITES)
        .collect();
    store
        .conn()
        .execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            rusqlite::params![FAVOURITES, json!(favourites).to_string()],
        )
        .map_err(broken)?;
    Ok(reply(Status::Ok, json!({ "favourites": favourites })))
}

fn broken(error: impl std::fmt::Display) -> JsonResponse {
    fail(Status::InternalServerError, format!("The settings database failed: {error}"))
}

#[cfg(test)]
mod tests;
