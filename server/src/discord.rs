//! The Discord bot: chat with Jammy from Discord.
//!
//! Each Discord channel, thread or DM the bot answers in is one Jammy chat (source `discord`), so the conversation also
//! shows in History and can be continued from the page. A message from an allowed user appends to that chat and starts
//! a reply through the same reply log the page uses ([`Replies::begin`]); the bot follows the log and edits its
//! Discord message as the reply grows. Messages from anyone else are ignored.
//!
//! Discord replies follow stricter rules than the page (see `docs/tool-safety.md`): the request carries
//! `"channel": "discord"`, which only this server sets, and the workspace then hides the memory index, asks before
//! memory and job tools and before shell commands that touch the memory folder, and always runs the shell risk check.
//! Every request for approval becomes a card with Approve once / Deny buttons that only trusted users can press.

use super::chats;
use super::commands;
use super::outputs::Outputs;
use super::replies::{launch, Log, Replies};
use super::request;
use super::store::Store;
use super::workspace::Workspace;
use super::{env_var, random_id, valid_token};
use rocket::tokio::{
    self,
    sync::watch,
    time::{sleep, timeout},
};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use serenity::all::{
    ButtonStyle, ChannelId, Client, ComponentInteraction, Context, CreateActionRow, CreateAttachment, CreateButton, CreateEmbed,
    CreateEmbedFooter, CreateInteractionResponse, CreateInteractionResponseMessage, CreateMessage, EditMessage, EventHandler,
    GatewayIntents, Http, Interaction, Message, MessageId, Ready,
};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Discord's limit is 2,000 characters a message; the rest is room for a closing code fence and a status line.
const CHUNK: usize = 1_900;
/// How often the bot's message is edited while a reply streams.
const EDIT_EVERY: Duration = Duration::from_millis(1_200);
/// Files up to this size are posted as attachments (Discord's limit without a boosted server is 10 MiB).
const ATTACH_LIMIT: u64 = 8 * 1024 * 1024;
const ATTACH_MAX: usize = 10;
const TITLE_CHARS: usize = 60;
const NEW_CHAT: &str = "!new";
/// The slash commands the bot answers itself; the agent's own (see [`commands::AGENT_COMMANDS`]) go to the agent.
const OWN_COMMANDS: &[(&str, &str, &str)] = &[
    ("new", "", "Start a new chat in this channel"),
    ("why", "", "Why the last reply used its model and effort"),
    ("help", "", "List the commands"),
];
/// The page's commands, which change the page or its settings, so the bot doesn't run them.
const PAGE_COMMANDS: &[&str] = &["retry", "compact", "clear", "model", "effort", "mode", "files"];

/// What the bot does with a message that starts with a slash.
#[derive(Debug, PartialEq)]
enum Command {
    New,
    Why,
    Help,

    PageOnly(String),
}

fn own_command(text: &str) -> Option<Command> {
    if text == NEW_CHAT {
        return Some(Command::New);
    }
    let (name, _) = commands::parse(text)?;
    match name.as_str() {
        "new" => Some(Command::New),
        "why" => Some(Command::Why),
        "help" => Some(Command::Help),
        _ if PAGE_COMMANDS.contains(&name.as_str()) => Some(Command::PageOnly(name)),
        _ => None,
    }
}

fn help_text() -> String {
    format!("**Commands**\n{}\n-# Anything else you type goes to Jammy as a message.", commands::help_lines(OWN_COMMANDS))
}

/// `/why`: the model, route and effort of the chat's latest reply that names its model, as the page's panel under
/// the model label says them.
pub fn why_text(chat: Option<&Value>) -> String {
    let reply = chat
        .and_then(|c| c["messages"].as_array())
        .and_then(|m| m.iter().rev().find(|m| m["role"] == "assistant" && m["by"]["model"].as_str().is_some_and(|s| !s.is_empty())));
    let Some(m) = reply else { return "There's no reply in this chat yet that says which model wrote it.".into() };
    let mut lines = vec![format!("**Model** {}", m["by"]["model"].as_str().unwrap_or_default())];
    let r = &m["routed"];
    let reason = r["reason"].as_str().filter(|s| !s.is_empty()).map(|s| format!(" “{s}”")).unwrap_or_default();
    let route = r["route"].as_str();
    lines.push(if r["model"].as_str().is_none() {
        "**Route** not routed: picked in the model menu, or auto routing was off for this chat.".into()
    } else if route.is_none() {
        match r["error"].as_str() {
            Some(e) => format!("**Route** none, the server default. The router failed: {e}"),
            None => "**Route** none, the server default.".into(),
        }
    } else if r["change"] == "up" {
        format!("**Route** {}, moved up from {} by the last message.{reason}", route.unwrap_or_default(), r["from"].as_str().unwrap_or("the default"))
    } else if r["change"] == "stay" {
        format!("**Route** {}, kept. A chat only moves up.{reason}", route.unwrap_or_default())
    } else {
        format!("**Route** {}, picked from the first message.{reason}", route.unwrap_or_default())
    });
    let raised: Vec<&Value> = m["raised"].as_array().into_iter().flatten().filter(|x| x["to"].is_string()).collect();
    for x in &raised {
        let why = x["reason"].as_str().filter(|s| !s.is_empty()).map(|s| format!(" “{s}”")).unwrap_or_default();
        lines.push(format!("**Effort** {} → {}, raised by Jammy.{why}", x["from"].as_str().unwrap_or("medium"), x["to"].as_str().unwrap_or_default()));
    }
    if raised.is_empty() {
        if let Some(effort) = m["by"]["effort"].as_str() {
            lines.push(format!("**Effort** {effort}{}", if r["effort"].is_string() { ", picked by the router." } else { "" }));
        }
    }
    lines.join("\n")
}

fn linked_chat(conn: &Connection, channel: &str) -> Option<Value> {
    let id: String = conn.query_row("SELECT chat_id FROM discord_links WHERE channel_id = ?1", [channel], |r| r.get(0)).optional().ok()??;
    chats::load(conn, &id).ok().flatten()
}

/// How a reply's tool calls show in Discord: `DISCORD_TOOLS` in `.env`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum ToolLines {
    /// A status line for every call, where it happened in the reply.
    All,
    /// One line at the end that counts the calls by tool; while the reply runs, the latest call.
    #[default]
    Summary,
    /// None at all. Approval cards still show.
    Off,
}

impl ToolLines {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "all" | "on" | "full" => Some(Self::All),
            "" | "summary" | "count" => Some(Self::Summary),
            "off" | "none" | "hide" | "hidden" => Some(Self::Off),
            _ => None,
        }
    }

}

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    token: String,
    /// Who the bot answers.
    allowed: HashSet<u64>,
    /// Who may answer approval cards: `DISCORD_APPROVERS`, or everyone allowed.
    approvers: HashSet<u64>,
    /// Channels where every message from an allowed user is answered. Elsewhere the bot must be mentioned (DMs always).
    channels: HashSet<u64>,
    /// `DISCORD_EFFORT`: the reasoning effort, `None` for Auto.
    effort: Option<&'static str>,
    /// `DISCORD_TOOLS`: how tool calls show.
    tools: ToolLines,
    public_url: Option<String>,
}

fn ids(name: &str) -> Result<HashSet<u64>, String> {
    env_var(name)
        .unwrap_or_default()
        .split([',', ' '])
        .filter(|id| !id.is_empty())
        .map(|id| id.parse::<u64>().map_err(|_| format!("{name} must be Discord ids (numbers) separated by commas, not {id:?}")))
        .collect()
}

impl Settings {
    pub fn from_env() -> Result<Option<Self>, String> {
        let Some(token) = env_var("DISCORD_TOKEN") else { return Ok(None) };
        let allowed = ids("DISCORD_ALLOWED_USERS")?;
        if allowed.is_empty() {
            return Err("DISCORD_TOKEN is set but DISCORD_ALLOWED_USERS is not. The bot drives a shell, so list the Discord user ids it may answer.".into());
        }
        let mut approvers = ids("DISCORD_APPROVERS")?;
        if approvers.is_empty() {
            approvers = allowed.clone();
        }
        // DISCORD_LEVEL (quick, deep or critical) is the name from before the thinking levels became efforts.
        let (name, value) = match env_var("DISCORD_EFFORT") {
            Some(value) => ("DISCORD_EFFORT", value),
            None => ("DISCORD_LEVEL", env_var("DISCORD_LEVEL").unwrap_or_default()),
        };
        let effort = request::parse_effort(&value).ok_or_else(|| format!("{name} must be auto, low, medium or high, not {value:?}"))?;
        let tools_value = env_var("DISCORD_TOOLS").unwrap_or_default();
        let tools = ToolLines::parse(&tools_value).ok_or_else(|| format!("DISCORD_TOOLS must be all, summary or off, not {tools_value:?}"))?;
        let public_url = env_var("JAMMY_PUBLIC_URL").map(|url| url.trim_end_matches('/').to_owned());
        Ok(Some(Self { token, allowed, approvers, channels: ids("DISCORD_CHANNELS")?, effort, tools, public_url }))
    }
}

/// Why a message should get an answer, or None to ignore it.
fn should_answer(settings: &Settings, author: u64, is_bot: bool, dm: bool, channel: u64, parent: Option<u64>, mentioned: bool) -> bool {
    !is_bot
        && settings.allowed.contains(&author)
        && (dm || mentioned || settings.channels.contains(&channel) || parent.is_some_and(|p| settings.channels.contains(&p)))
}

/// The message without mentions of the bot.
fn strip_mentions(text: &str, bot: u64) -> String {
    text.replace(&format!("<@{bot}>"), "").replace(&format!("<@!{bot}>"), "").trim().to_owned()
}

/// Splits a reply into Discord messages of at most `limit` characters, at line ends where it can. A code block cut in
/// two is closed at the end of one message and opened again, with its language, at the start of the next.
pub fn split_message(text: &str, limit: usize) -> Vec<String> {
    let mut chunks = Vec::new();
    let mut current = String::new();
    let mut fence: Option<String> = None;
    let len = |s: &str| s.chars().count();
    let room = |fence: &Option<String>| limit.saturating_sub(if fence.is_some() { 4 } else { 0 });
    for line in text.split_inclusive('\n') {
        let mut line = line.to_owned();
        while !line.is_empty() {
            if len(&current) + len(&line) <= room(&fence) {
                current.push_str(&line);
                line.clear();
                break;
            }
            if current.trim().is_empty() || len(&line) > room(&fence) {
                // A line too long for any message: cut it at the room left.
                let take = room(&fence).saturating_sub(len(&current)).max(1);
                let head: String = line.chars().take(take).collect();
                line = line.chars().skip(take).collect();
                current.push_str(&head);
            }
            let mut done = std::mem::take(&mut current);
            if fence.is_some() {
                if !done.ends_with('\n') {
                    done.push('\n');
                }
                done.push_str("```");
            }
            chunks.push(done.trim_end().to_owned());
            if let Some(open) = &fence {
                current = format!("{open}\n");
            }
        }
        let trimmed = line_fence(&current);
        if let Some(opening) = trimmed {
            fence = if fence.is_some() { None } else { Some(opening) };
        }
    }
    if !current.trim().is_empty() {
        chunks.push(current.trim_end().to_owned());
    }
    chunks
}

/// Whether the last line added to `current` opens or closes a code block, and its opening (```lang).
fn line_fence(current: &str) -> Option<String> {
    let last = current.trim_end_matches('\n').rsplit('\n').next()?.trim();
    last.starts_with("```").then(|| last.to_owned())
}

/// What the bot shows for a reply: its text, with its tool calls shown the way `mode` says.
#[derive(Default)]
struct View {
    mode: ToolLines,
    pieces: Vec<Piece>,
    tools: HashMap<String, usize>,
    error: Option<String>,
    stopped: bool,
}

enum Piece {
    Text(String),
    Tool { line: String, name: String, ok: Option<bool> },
}

impl View {
    fn text(&mut self, delta: &str) {
        match self.pieces.last_mut() {
            Some(Piece::Text(text)) => text.push_str(delta),
            _ => self.pieces.push(Piece::Text(delta.to_owned())),
        }
    }

    fn tool(&mut self, id: &str, emoji: &str, tool: &str, label: &str) {
        let label: String = label.replace('`', "'").chars().take(120).collect();
        let line = if label.is_empty() { format!("{emoji} {tool}") } else { format!("{emoji} {tool}: `{label}`") };
        self.tools.insert(id.to_owned(), self.pieces.len());
        let name = if emoji.is_empty() { tool.to_owned() } else { format!("{emoji} {tool}") };
        self.pieces.push(Piece::Tool { line, name, ok: None });
    }

    fn tool_end(&mut self, id: &str, ok: bool) {
        if let Some(Piece::Tool { ok: done, .. }) = self.tools.get(id).and_then(|&i| self.pieces.get_mut(i)) {
            *done = Some(ok);
        }
    }

    fn with_mode(mode: ToolLines) -> Self {
        Self { mode, ..Self::default() }
    }

    /// One line for all the calls: each tool with how often it ran, in the order first used, and how many failed.
    /// While the reply runs it ends with the latest call.
    fn summary(&self, working: bool) -> Option<String> {
        let mut counts: Vec<(&str, usize)> = Vec::new();
        let (mut failed, mut latest) = (0, None);
        for piece in &self.pieces {
            if let Piece::Tool { line, name, ok } = piece {
                match counts.iter_mut().find(|(n, _)| n == name) {
                    Some((_, count)) => *count += 1,
                    None => counts.push((name, 1)),
                }
                failed += usize::from(*ok == Some(false));
                latest = Some((line, ok));
            }
        }
        let (line, ok) = latest?;
        let total: usize = counts.iter().map(|(_, c)| c).sum();
        let tools = counts.iter().map(|(n, c)| if *c > 1 { format!("{n} ×{c}") } else { (*n).to_owned() }).collect::<Vec<_>>().join(" · ");
        let calls = if total == 1 { "1 tool call".to_owned() } else { format!("{total} tool calls") };
        let failed = if failed > 0 { format!(", {failed} failed") } else { String::new() };
        let mut out = format!("-# {calls}: {tools}{failed}");
        if working && ok.is_none() {
            out.push_str(&format!("\n-# {line} …"));
        }
        Some(out)
    }

    fn render(&self, working: bool) -> String {
        let mut out = String::new();
        for piece in &self.pieces {
            match piece {
                Piece::Text(text) => out.push_str(text),
                Piece::Tool { .. } if self.mode != ToolLines::All => {
                    // A call between two bits of text still ends a line, as it does on the page.
                    if !out.is_empty() && !out.ends_with('\n') {
                        out.push('\n');
                    }
                }
                Piece::Tool { line, ok, .. } => {
                    if !out.is_empty() && !out.ends_with('\n') {
                        out.push('\n');
                    }
                    let mark = match ok {
                        Some(true) => "",
                        Some(false) => " (failed)",
                        None => " …",
                    };
                    out.push_str(&format!("-# {line}{mark}\n"));
                }
            }
        }
        let mut out = out.trim().to_owned();
        if self.mode == ToolLines::Summary {
            if let Some(summary) = self.summary(working) {
                if !out.is_empty() {
                    out.push_str("\n\n");
                }
                out.push_str(&summary);
            }
        }
        if let Some(error) = &self.error {
            out.push_str(&format!("\n\n**Something went wrong.** {error}"));
        } else if self.stopped {
            out.push_str("\n-# Stopped.");
        } else if working && out.is_empty() {
            out.push_str("-# Working…");
        }
        out.trim().to_owned()
    }
}

/// One event of a reply's log, as the bot uses it.
#[derive(Debug, PartialEq)]
enum Step {
    Nothing,
    Approval(Value),
    Resolved { id: String, choice: String },
    End { outputs: Option<Value> },
}

fn apply(view: &mut View, frame: &[u8]) -> Step {
    let Some(record) = std::str::from_utf8(frame)
        .ok()
        .and_then(|f| f.strip_prefix("data: "))
        .and_then(|f| serde_json::from_str::<Value>(f.trim_end()).ok())
    else {
        return Step::Nothing;
    };
    match record["type"].as_str().unwrap_or_default() {
        "data" => {
            let text = record["text"].as_str().unwrap_or_default();
            let mut lines = text.lines();
            let name = lines.next().unwrap_or_default();
            let data: Value = lines.next().and_then(|d| d.strip_prefix("data: ")).and_then(|d| serde_json::from_str(d).ok()).unwrap_or(Value::Null);
            let field = |key: &str| data[key].as_str().unwrap_or_default().to_owned();
            match name {
                "event: text" => view.text(&field("delta")),
                "event: tool.start" => view.tool(&field("id"), data["emoji"].as_str().unwrap_or("🔧"), &field("tool"), &field("label")),
                "event: tool.end" => view.tool_end(&field("id"), data["ok"] != false),
                "event: approval" => return Step::Approval(data),
                "event: approval.resolved" => return Step::Resolved { id: field("id"), choice: field("choice") },
                // A workspace that refused the request sends its answer instead of events.
                _ if !name.starts_with("event: ") && !text.trim().is_empty() => view.error = Some(text.chars().take(400).collect()),
                _ => {}
            }
            Step::Nothing
        }
        "error" => {
            view.error = Some(record["message"].as_str().unwrap_or("The reply failed.").to_owned());
            Step::End { outputs: None }
        }
        "stopped" => {
            view.stopped = true;
            Step::End { outputs: None }
        }
        "done" => Step::End { outputs: record.get("outputs").cloned() },
        _ => Step::Nothing,
    }
}

/// The approval card: what wants to run and why it asks.
fn approval_card(request: &Value) -> (String, String) {
    let tool = request["tool"].as_str().unwrap_or("tool");
    let reason = request["reason"].as_str().unwrap_or_default();
    let why = match request["level"].as_str() {
        Some(level) => format!("Rated **{level}** risk: {reason}"),
        None => reason.to_owned(),
    };
    let what = if tool == "shell" {
        let command: String = request["args"]["command"].as_str().unwrap_or_default().replace("```", "'''").chars().take(1_500).collect();
        format!("Jammy wants to run:\n```sh\n{command}\n```")
    } else {
        let label = request["label"].as_str().unwrap_or_default().replace('`', "'");
        let server = request["server"].as_str().map(|s| format!(" on **{s}**")).unwrap_or_default();
        let args = serde_json::to_string_pretty(&request["args"]).unwrap_or_default().replace("```", "'''");
        let args: String = args.chars().take(1_200).collect();
        format!("Jammy wants to use **{tool}**{server}: `{label}`\n```json\n{args}\n```")
    };
    (format!("{what}\n{why}"), tool.to_owned())
}

fn custom_id(action: &str, reply: &str, request: &str) -> String {
    format!("jammy:{action}:{reply}:{request}")
}

/// `(action, reply id, approval id)` from a button's custom id.
fn parse_custom_id(id: &str) -> Option<(&str, &str, &str)> {
    let mut parts = id.strip_prefix("jammy:")?.splitn(3, ':');
    let (action, reply, request) = (parts.next()?, parts.next()?, parts.next().unwrap_or_default());
    (valid_token(reply) && ["once", "deny", "stop"].contains(&action)).then_some((action, reply, request))
}

/// Appends a Discord message to its channel's chat (making the chat on the first message, or after `!new`) with an
/// empty assistant message waiting for reply `reply_id`. Returns the workspace request for that reply, built the way
/// the page's replies are ([`request::build`]), marked as coming from Discord, and the chat and message it answers.
pub fn add_turn(conn: &mut Connection, channel: &str, text: &str, author: &str, reply_id: &str, effort: Option<&str>) -> Result<(Value, (String, String)), String> {
    let linked: Option<String> = conn
        .query_row("SELECT chat_id FROM discord_links WHERE channel_id = ?1", [channel], |r| r.get(0))
        .optional()
        .map_err(|e| e.to_string())?;
    let now = chats::now_ms();
    let message_id = random_id();
    let question = json!({ "id": random_id(), "role": "user", "content": text, "t": now, "discord": { "author": author } });
    let answer = json!({ "id": message_id, "role": "assistant", "content": "", "t": now, "tt": [], "reply": reply_id });
    let title: String = text.lines().next().unwrap_or("Discord").chars().take(TITLE_CHARS).collect();
    let chat_id = chats::append(conn, linked.as_deref(), &title, "discord", &[question, answer]).map_err(|e| format!("{e:?}"))?;
    conn.execute(
        "INSERT INTO discord_links (channel_id, chat_id) VALUES (?1, ?2) ON CONFLICT(channel_id) DO UPDATE SET chat_id = excluded.chat_id",
        params![channel, chat_id],
    )
    .map_err(|e| e.to_string())?;
    let mut body = request::build(conn, &chat_id, &message_id, None, effort)?;
    body["channel"] = json!("discord");
    Ok((body, (chat_id, message_id)))
}

fn unlink(conn: &Connection, channel: &str) -> rusqlite::Result<()> {
    conn.execute("DELETE FROM discord_links WHERE channel_id = ?1", [channel]).map(|_| ())
}

struct Bot {
    settings: Settings,
    store: Arc<Store>,
    replies: Replies,
    workspace: Option<Arc<Workspace>>,
    outputs: Option<Arc<Outputs>>,
    me: OnceLock<u64>,
    /// The reply running in each channel, so a second message waits its turn.
    busy: Mutex<HashMap<u64, String>>,
    /// Who pressed an approval card's button, to show on the card once it is settled.
    answered_by: Mutex<HashMap<String, String>>,
}

/// Starts the bot when `DISCORD_TOKEN` is set. It reconnects by itself after a network drop; if the gateway refuses it
/// outright (a bad token, or the message content intent switched off) it says why and tries again a minute later.
pub fn start(settings: Settings, store: Arc<Store>, replies: Replies, workspace: Option<Arc<Workspace>>, outputs: Option<Arc<Outputs>>) {
    let bot = Arc::new(Bot {
        settings,
        store,
        replies,
        workspace,
        outputs,
        me: OnceLock::new(),
        busy: Mutex::default(),
        answered_by: Mutex::default(),
    });
    tokio::spawn(async move {
        let intents = GatewayIntents::GUILD_MESSAGES | GatewayIntents::DIRECT_MESSAGES | GatewayIntents::MESSAGE_CONTENT;
        loop {
            let client = Client::builder(&bot.settings.token, intents).event_handler_arc(bot.clone()).await;
            match client {
                Ok(mut client) => {
                    if let Err(e) = client.start().await {
                        eprintln!("jammy: the Discord bot stopped: {e}");
                    }
                }
                Err(e) => eprintln!("jammy: can't start the Discord bot: {e}"),
            }
            sleep(Duration::from_secs(60)).await;
        }
    });
}

#[serenity::async_trait]
impl EventHandler for Bot {
    async fn ready(&self, _: Context, ready: Ready) {
        let _ = self.me.set(ready.user.id.get());
        println!("jammy: the Discord bot is connected as {}", ready.user.name);
    }

    async fn message(&self, ctx: Context, msg: Message) {
        let Some(&me) = self.me.get() else { return };
        if msg.author.bot || !self.settings.allowed.contains(&msg.author.id.get()) {
            return;
        }
        let channel = msg.channel_id.get();
        let dm = msg.guild_id.is_none();
        let mentioned = msg.mentions.iter().any(|u| u.id.get() == me);
        // A thread is answered when the channel it belongs to is listed.
        let parent = if dm || mentioned || self.settings.channels.contains(&channel) || self.settings.channels.is_empty() {
            None
        } else {
            msg.channel_id.to_channel(&ctx).await.ok().and_then(|c| c.guild()).and_then(|c| c.parent_id).map(|p| p.get())
        };
        if !should_answer(&self.settings, msg.author.id.get(), msg.author.bot, dm, channel, parent, mentioned) {
            return;
        }
        let mut text = strip_mentions(&msg.content, me);
        for file in &msg.attachments {
            text.push_str(&format!("\n[Attached in Discord: {} ({} bytes), download it from {}]", file.filename, file.size, file.url));
        }
        let text = text.trim().to_owned();
        if text.is_empty() {
            return;
        }
        let say = |words: &str| CreateMessage::new().content(words).reference_message(&msg);
        if let Some(command) = own_command(&text) {
            let store = self.store.clone();
            let key = channel.to_string();
            let answer = match command {
                Command::New => {
                    let _ = tokio::task::spawn_blocking(move || unlink(&store.conn(), &key)).await;
                    "Started a new chat. The old one stays in Jammy's History.".to_owned()
                }
                Command::Why => tokio::task::spawn_blocking(move || why_text(linked_chat(&store.conn(), &key).as_ref())).await.unwrap_or_default(),
                Command::Help => help_text(),

                Command::PageOnly(name) => format!("`/{name}` works in the Jammy page only. Type `/help` for what works here."),
            };
            let _ = msg.channel_id.send_message(&ctx.http, say(&answer)).await;
            return;
        }
        if self.workspace.is_none() {
            let _ = msg.channel_id.send_message(&ctx.http, say("Jammy has no backend configured (WORKSPACE_URL), so it can't answer.")).await;
            return;
        }
        let reply_id = random_id();
        let free = {
            let mut busy = self.busy.lock().unwrap();
            !busy.contains_key(&channel) && busy.insert(channel, reply_id.clone()).is_none()
        };
        if !free {
            let _ = msg.channel_id.send_message(&ctx.http, say("I'm still on the last message. Wait for it, or press Stop on it first.")).await;
            return;
        }
        let store = self.store.clone();
        let (key, author, id, effort) = (channel.to_string(), msg.author.name.clone(), reply_id.clone(), self.settings.effort);
        let built = tokio::task::spawn_blocking(move || add_turn(&mut store.conn(), &key, &text, &author, &id, effort)).await;
        let started = match built {
            Ok(Ok((body, target))) => launch(&self.replies, self.outputs.clone(), self.workspace.clone(), reply_id.clone(), body, Some(target))
                .map_err(|status| format!("Jammy couldn't start the reply ({status})."))
                .and_then(|_| self.replies.follow(&reply_id).ok_or_else(|| "The reply vanished.".to_owned())),
            Ok(Err(e)) => Err(format!("Jammy couldn't save the message: {e}")),
            Err(e) => Err(e.to_string()),
        };
        match started {
            Ok(log) => self.relay(&ctx.http, msg.channel_id, &msg, &reply_id, log).await,
            Err(e) => {
                let _ = msg.channel_id.send_message(&ctx.http, say(&e)).await;
            }
        }
        self.busy.lock().unwrap().remove(&channel);
    }

    async fn interaction_create(&self, ctx: Context, interaction: Interaction) {
        if let Interaction::Component(press) = interaction {
            self.pressed(&ctx, &press).await;
        }
    }
}

impl Bot {
    /// Follows a reply's log and mirrors it into Discord until it ends.
    async fn relay(&self, http: &Http, channel: ChannelId, question: &Message, reply_id: &str, mut log: watch::Receiver<Log>) {
        let stop_row = || vec![CreateActionRow::Buttons(vec![CreateButton::new(custom_id("stop", reply_id, "")).label("Stop").style(ButtonStyle::Secondary)])];
        let first = CreateMessage::new().content("-# Working…").reference_message(question).components(stop_row());
        let Ok(first) = channel.send_message(http, first).await else { return };
        let mut posted: Vec<(MessageId, String)> = vec![(first.id, "-# Working…".into())];
        let mut cards: HashMap<String, (MessageId, String, String)> = HashMap::new();
        let mut view = View::with_mode(self.settings.tools);
        let mut offset = 0;
        let mut last_edit = Instant::now();
        let mut last_typing = Instant::now() - Duration::from_secs(60);
        let mut dirty = false;
        let outputs = loop {
            let (frames, finished) = {
                let state = log.borrow_and_update();
                (state.frames[offset.min(state.frames.len())..].to_vec(), state.finished.is_some())
            };
            offset += frames.len();
            let mut ended = None;
            for frame in &frames {
                match apply(&mut view, frame) {
                    Step::Nothing => dirty = true,
                    Step::Approval(request) => {
                        let id = request["id"].as_str().unwrap_or_default().to_owned();
                        if let Some(card) = self.post_card(http, channel, reply_id, &request).await {
                            cards.insert(id, card);
                        }
                    }
                    Step::Resolved { id, choice } => {
                        if let Some((message, body, tool)) = cards.remove(&id) {
                            let by = self.answered_by.lock().unwrap().remove(&id);
                            settle_card(http, channel, message, &body, &tool, &choice, by.as_deref()).await;
                        }
                    }
                    Step::End { outputs } => ended = Some(outputs),
                }
            }
            if let Some(outputs) = ended {
                break outputs;
            }
            if dirty && last_edit.elapsed() >= EDIT_EVERY {
                self.sync(http, channel, &mut posted, &view.render(true), true, reply_id).await;
                last_edit = Instant::now();
                dirty = false;
            }
            if last_typing.elapsed() >= Duration::from_secs(8) && cards.is_empty() {
                let _ = channel.broadcast_typing(http).await;
                last_typing = Instant::now();
            }
            if finished {
                break None;
            }
            let _ = timeout(EDIT_EVERY, log.changed()).await;
        };
        self.sync(http, channel, &mut posted, &view.render(false), false, reply_id).await;
        for (id, (message, body, tool)) in cards {
            settle_card(http, channel, message, &body, &tool, "expired", None).await;
            self.answered_by.lock().unwrap().remove(&id);
        }
        if let Some(manifest) = outputs {
            self.post_files(http, channel, &manifest).await;
        }
    }

    /// Makes the posted messages show `text`: edits the ones that changed and sends new ones as it grows. Only the last
    /// message carries the Stop button, and only while the reply runs.
    async fn sync(&self, http: &Http, channel: ChannelId, posted: &mut Vec<(MessageId, String)>, text: &str, working: bool, reply_id: &str) {
        let stop_row = || vec![CreateActionRow::Buttons(vec![CreateButton::new(custom_id("stop", reply_id, "")).label("Stop").style(ButtonStyle::Secondary)])];
        let mut chunks = split_message(text, CHUNK);
        if chunks.is_empty() {
            chunks.push("-# (no answer)".into());
        }
        let last = chunks.len() - 1;
        for (i, chunk) in chunks.iter().enumerate() {
            let components = if working && i == last { stop_row() } else { vec![] };
            if let Some((id, shown)) = posted.get_mut(i) {
                // When the reply ends, the last message is edited even if its text is the same, to drop the Stop button.
                if (shown != chunk || (!working && i == last))
                    && channel.edit_message(http, *id, EditMessage::new().content(chunk).components(components)).await.is_ok()
                {
                    *shown = chunk.clone();
                }
            } else if let Ok(sent) = channel.send_message(http, CreateMessage::new().content(chunk).components(components)).await {
                if let Some((id, shown)) = posted.last() {
                    let _ = channel.edit_message(http, *id, EditMessage::new().content(shown).components(vec![])).await;
                }
                posted.push((sent.id, chunk.clone()));
            }
        }
    }

    async fn post_card(&self, http: &Http, channel: ChannelId, reply_id: &str, request: &Value) -> Option<(MessageId, String, String)> {
        let id = request["id"].as_str().filter(|id| !id.is_empty() && id.len() <= 40)?;
        let (body, tool) = approval_card(request);
        let embed = CreateEmbed::new()
            .title("Approval needed")
            .description(&body)
            .colour(0xf59e0b)
            .footer(CreateEmbedFooter::new("Only trusted users can answer. It is denied after 10 minutes."));
        let buttons = vec![CreateActionRow::Buttons(vec![
            CreateButton::new(custom_id("once", reply_id, id)).label("Approve once").style(ButtonStyle::Success),
            CreateButton::new(custom_id("deny", reply_id, id)).label("Deny").style(ButtonStyle::Danger),
        ])];
        let sent = channel.send_message(http, CreateMessage::new().embed(embed).components(buttons)).await.ok()?;
        Some((sent.id, body, tool))
    }

    async fn post_files(&self, http: &Http, channel: ChannelId, manifest: &Value) {
        let Some(outputs) = self.outputs.clone() else { return };
        let id = manifest["id"].as_str().unwrap_or_default().to_owned();
        let files: Vec<(String, u64)> = manifest["files"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|f| Some((f["name"].as_str()?.to_owned(), f["size"].as_u64().unwrap_or(0))))
            .collect();
        let (attach_id, wanted) = (id.clone(), files.clone());
        let read = tokio::task::spawn_blocking(move || {
            let mut attached = Vec::new();
            let mut left = Vec::new();
            for (name, size) in wanted {
                match (attached.len() < ATTACH_MAX && size <= ATTACH_LIMIT).then(|| outputs.read(&attach_id, &name, ATTACH_LIMIT)).flatten() {
                    Some(bytes) => attached.push(CreateAttachment::bytes(bytes, name)),
                    None => left.push(name),
                }
            }
            (attached, left)
        })
        .await;
        let Ok((attached, left)) = read else { return };
        let mut note = String::new();
        if !left.is_empty() {
            note = match &self.settings.public_url {
                Some(url) => left.iter().map(|name| format!("-# [{name}]({url}/api/outputs/{id}/{})", encode(name))).collect::<Vec<_>>().join("\n"),
                None => format!("-# Too large for Discord, open the chat in Jammy for: {}", left.join(", ")),
            };
        }
        if attached.is_empty() && note.is_empty() {
            return;
        }
        let _ = channel.send_message(http, CreateMessage::new().content(note).add_files(attached)).await;
    }

    async fn pressed(&self, ctx: &Context, press: &ComponentInteraction) {
        let user = press.user.id.get();
        let Some((action, reply, request)) = parse_custom_id(&press.data.custom_id) else { return };
        let allowed = if action == "stop" { &self.settings.allowed } else { &self.settings.approvers };
        let private = |words: &str| CreateInteractionResponse::Message(CreateInteractionResponseMessage::new().content(words).ephemeral(true));
        if !allowed.contains(&user) {
            let _ = press.create_response(&ctx.http, private("Only trusted users can answer this.")).await;
            return;
        }
        if action == "stop" {
            self.replies.stop(reply);
            let _ = press.create_response(&ctx.http, CreateInteractionResponse::Acknowledge).await;
            return;
        }
        self.answered_by.lock().unwrap().insert(request.to_owned(), press.user.name.clone());
        let body = json!({ "id": request, "choice": action }).to_string().into_bytes();
        let status = self.replies.answer(reply, body, self.workspace.as_deref()).await;
        let response = if status.code < 300 {
            CreateInteractionResponse::Acknowledge
        } else {
            self.answered_by.lock().unwrap().remove(request);
            private(if status.code == 410 || status.code == 404 { "This was already answered or has expired." } else { "Jammy couldn't pass the answer on. Try again." })
        };
        let _ = press.create_response(&ctx.http, response).await;
    }
}

async fn settle_card(http: &Http, channel: ChannelId, message: MessageId, body: &str, tool: &str, choice: &str, by: Option<&str>) {
    let (title, colour) = match choice {
        "approved" => ("Approved", 0x22c55e),
        "denied" => ("Denied", 0xef4444),
        _ => ("No answer, so it was denied", 0x6b7280),
    };
    let footer = by.map(|name| format!("{title} by {name}")).unwrap_or_else(|| format!("{title} ({tool})"));
    let embed = CreateEmbed::new().title(title).description(body).colour(colour).footer(CreateEmbedFooter::new(footer));
    let _ = channel.edit_message(http, message, EditMessage::new().embed(embed).components(vec![])).await;
}

fn encode(name: &str) -> String {
    name.bytes()
        .map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect()
}

#[cfg(test)]
mod tests;
