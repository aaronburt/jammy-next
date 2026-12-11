// Slash commands in the composer. Typing "/" at the start of a message opens a list of the commands with a one-line
// hint each, filtered as you type; Up/Down move, Enter or Tab picks, Escape closes. Some commands, and the values of
// /model, /effort and /mode, get their own list once the command is typed.
//
// The page runs its own commands at once (a new chat, the model, the safety mode…). The agent's commands (/remember,
// /sh and the rest) are sent as the typed message; the server turns them into the instruction the model reads
// (server/src/commands.rs, which has the same list), so they work the same from Discord, and /sh goes through the
// shell safety mode like any other command the agent runs.
import { autosize, regenerate, updateSend } from "./composer.js";
import { input } from "./dom.js";
import { draft, saveDrafts } from "./drafts.js";
import { showFiles } from "./files.js";
import { open } from "./history.js";
import { showJobs } from "./jobs.js";
import { modelNames, pickEffort, pickModel } from "./models.js";
import { renderAll } from "./render.js";
import { choose as chooseSafety } from "./safety.js";
import { column } from "./scroll.js";
import { active, activeReply, save, state } from "./state.js";
import { freshSummary } from "./tools.js";
import { $ } from "./util.js";

const popup = $("slash"), note = $("cmdNote");

const idle = () => { if (activeReply()) throw new Error("Wait for the reply to finish, or stop it first."); };
const chat = () => { const c = active(); if (!c?.messages.length) throw new Error("This chat is empty."); return c; };

// `run` returns what to say, or throws with why it couldn't. A command with `agent: true` is sent to the agent.
export const COMMANDS = [
  { name: "new", hint: "Start a new chat", group: "Chat", run: () => { open(null); return ""; } },
  { name: "retry", hint: "Write the last reply again", group: "Chat", run: () => { idle(); chat(); regenerate(); return ""; } },
  { name: "compact", hint: "Summarise this chat and carry on in a fresh one", group: "Chat", run: () => { idle(); freshSummary(chat()); return ""; } },
  { name: "clear", hint: "Clear this chat's messages", group: "Chat", run: () => clearChat() },
  { name: "model", args: "<name>", hint: "Pick the model, or auto", group: "Model", choices: () => ["auto", ...modelNames()], run: (rest) => pickModel(rest) },
  { name: "effort", args: "<auto|low|medium|high>", hint: "Set the reasoning effort", group: "Model", choices: () => ["auto", "low", "medium", "high"], run: (rest) => pickEffort(rest) },
  { name: "why", hint: "Why the last reply used its model and effort", group: "Model", run: () => showWhy() },
  { name: "mode", args: "<auto|approval|off>", hint: "Set the shell safety mode", group: "Safety", choices: () => ["auto", "approval", "off"], run: (rest) => setMode(rest) },
  { name: "remember", args: "<what to save>", hint: "Save something to memory", group: "Memory", agent: true },
  { name: "forget", args: "<which memory>", hint: "Delete a saved memory", group: "Memory", agent: true },
  { name: "memories", hint: "List what's saved in memory", group: "Memory", agent: true },
  { name: "schedule", args: "\"<when>\" <prompt>", hint: "Schedule a job, such as /schedule \"every day 8am\" news digest", group: "Jobs", agent: true },
  { name: "jobs", hint: "Open Scheduled jobs", group: "Jobs", run: () => { showJobs(); return ""; } },
  { name: "search", args: "<query>", hint: "Search the web, and nothing else", group: "Tools", agent: true },
  { name: "read", args: "<url>", hint: "Read a web page and summarise it", group: "Tools", agent: true },
  { name: "sh", args: "<command>", hint: "Run a shell command as typed, under the shell safety mode", group: "Tools", agent: true },
  { name: "files", hint: "Open Uploaded files", group: "Files", run: () => {
    if ($("filesTab").hidden) throw new Error("Uploads aren't set up on this server (JAMMY_DATA_DIR).");
    showFiles(); return "";
  } },
];
const byName = new Map(COMMANDS.map((c) => [c.name, c]));

// `/name rest`, or null for anything else (such as a path like /etc/hosts, which is sent as typed).
export function parseCommand(text) {
  const m = /^\/([a-z]+)(?:\s+([\s\S]*))?$/i.exec(text.trim());
  const command = m && byName.get(m[1].toLowerCase());
  return command ? { command, rest: (m[2] || "").trim() } : null;
}

// Called before a message is sent. True when the text was a command the page handled (or refused), so it isn't sent.
export function handles(text) {
  const parsed = parseCommand(text);
  return !!parsed && (!parsed.command.agent || (!!parsed.command.args && !parsed.rest));
}
export async function runTyped(text) {
  if (!handles(text)) return false;
  const { command, rest } = parseCommand(text);
  if (command.agent) { say(`/${command.name} needs ${command.args}.`, true); return true; }
  clearInput();
  try { const out = await command.run(rest); if (out !== null) say(out); }
  catch (err) { say(err.message || String(err), true); }
  return true;
}

function clearInput() { input.value = ""; draft().text = ""; saveDrafts(); autosize(); updateSend(); closeSlash(); }

let noteTimer = 0;
function say(text, err = false, action) {
  clearTimeout(noteTimer);
  note.replaceChildren();
  note.hidden = !text;
  note.classList.toggle("err", err);
  if (!text) return;
  note.append(text);
  if (action) {
    const b = document.createElement("button"); b.type = "button"; b.textContent = action.label;
    b.onclick = () => { action.run(); say(""); input.focus(); };
    note.append(" ", b);
  }
  noteTimer = setTimeout(() => say(""), action ? 15000 : 6000);
}

function clearChat() {
  idle();
  const c = chat();
  const kept = c.messages;
  c.messages = []; c.updated = Date.now();
  save(); renderAll();
  say("Cleared this chat.", false, { label: "Undo", run: () => {
    if (active() !== c || c.messages.length || activeReply()) return;
    c.messages = kept; c.updated = Date.now(); save(); renderAll();
  } });
  return null;
}

function showWhy() {
  const labels = column.querySelectorAll(".msg .by");
  const by = labels[labels.length - 1];
  if (!by) throw new Error("No reply in this chat says which model wrote it yet.");
  if (by.getAttribute("aria-expanded") !== "true") by.click();
  by.scrollIntoView({ block: "nearest", behavior: "smooth" });
  by.focus({ preventScroll: true });
  return "";
}

async function setMode(rest) {
  const mode = rest.toLowerCase();
  if (!["auto", "approval", "off"].includes(mode)) throw new Error("The shell safety mode is auto, approval or off.");
  const problem = await chooseSafety(mode);
  if (problem) throw new Error(problem);
  return `Shell safety: ${mode[0].toUpperCase() + mode.slice(1)}.`;
}

// The popup. `state.slash` is { items, sel } while it is open.
function slashUpdate() {
  const pos = input.selectionStart == null ? input.value.length : input.selectionStart;
  const before = input.value.slice(0, pos);
  const name = /^\/([a-z]*)$/i.exec(before);
  const arg = !name && /^\/([a-z]+)\s+(\S*)$/i.exec(before);
  let items = [];
  if (name) {
    const q = name[1].toLowerCase();
    const starts = COMMANDS.filter((c) => c.name.startsWith(q));
    // Then names that have it inside, and only when no name starts with it, hints that mention it.
    const within = q ? COMMANDS.filter((c) => !c.name.startsWith(q) && (c.name.includes(q) || (!starts.length && q.length > 2 && c.hint.toLowerCase().includes(q)))) : [];
    items = [...starts, ...within].map((c) => ({ command: c, label: "/" + c.name + (c.args ? " " + c.args : ""), hint: c.hint, group: c.group }));
  } else if (arg) {
    const command = byName.get(arg[1].toLowerCase());
    const q = arg[2].toLowerCase();
    const rank = (v) => (v.toLowerCase() === q || v.split("/").pop().toLowerCase() === q ? 0 : v.toLowerCase().startsWith(q) ? 1 : 2);
    if (command?.choices) items = command.choices().filter((v) => v.toLowerCase().includes(q)).sort((a, b) => rank(a) - rank(b)).slice(0, 40).map((v) => ({ command, value: v, label: v, hint: "", group: "/" + command.name }));
  }
  if (!items.length) { closeSlash(); return; }
  const key = name ? "n:" + name[1] : "a:" + arg[1] + ":" + arg[2];
  state.slash = { items, key, sel: state.slash?.key === key ? Math.min(state.slash.sel, items.length - 1) : 0 };
  renderSlash();
}
export function closeSlash() { state.slash = null; popup.hidden = true; popup.replaceChildren(); input.removeAttribute("aria-activedescendant"); }
export const slashOpen = () => !!state.slash?.items.length;

function renderSlash() {
  popup.replaceChildren(); popup.hidden = false;
  state.slash.items.forEach((it, i) => {
    if (it.group !== state.slash.items[i - 1]?.group) { const h = document.createElement("div"); h.className = "eyebrow"; h.textContent = it.group; popup.appendChild(h); }
    const b = document.createElement("button"); b.type = "button"; b.className = "opt"; b.id = "slash-" + i;
    b.setAttribute("role", "option"); b.setAttribute("aria-selected", String(i === state.slash.sel));
    b.innerHTML = `<span class="tx"><span class="t"></span><span class="d"></span></span>`;
    b.querySelector(".t").textContent = it.label; b.querySelector(".d").textContent = it.hint;
    if (!it.hint) b.querySelector(".d").remove();
    b.onmousedown = (e) => e.preventDefault();
    b.onclick = () => slashPick(it);
    b.onmousemove = () => { if (state.slash.sel !== i) { state.slash.sel = i; renderSlash(); } };
    popup.appendChild(b);
    if (i === state.slash.sel) setTimeout(() => b.scrollIntoView({ block: "nearest" }), 0);
  });
  input.setAttribute("aria-activedescendant", "slash-" + state.slash.sel);
}

// Picking a command that takes nothing, or a value, runs it. A command that takes text is filled in to finish typing.
function slashPick(it) {
  const { command } = it;
  const rest = input.value.slice(input.selectionStart ?? input.value.length).replace(/^\S*/, "");
  if (it.value != null) { input.value = `/${command.name} ${it.value}`; submitTyped(); return; }
  if (!command.args) { input.value = "/" + command.name; submitTyped(); return; }
  input.value = `/${command.name} ` + rest.trimStart();
  draft().text = input.value; saveDrafts(); autosize(); updateSend();
  const at = command.name.length + 2;
  input.focus(); input.setSelectionRange(at, at);
  slashUpdate();
}
function submitTyped() {
  draft().text = input.value; saveDrafts(); closeSlash();
  if (handles(input.value)) runTyped(input.value);
  else $("composer").requestSubmit();
}

input.addEventListener("input", slashUpdate);
input.addEventListener("click", slashUpdate);
input.addEventListener("keyup", (e) => { if (e.key === "ArrowLeft" || e.key === "ArrowRight" || e.key === "Home" || e.key === "End") slashUpdate(); });
input.addEventListener("blur", () => setTimeout(() => { if (document.activeElement !== input) closeSlash(); }, 150));
input.addEventListener("keydown", (e) => {
  if (!slashOpen() || e.isComposing) return;
  const n = state.slash.items.length;
  if (e.key === "Escape") { e.preventDefault(); e.stopPropagation(); closeSlash(); }
  else if (e.key === "ArrowDown" || e.key === "ArrowUp") { e.preventDefault(); state.slash.sel = (state.slash.sel + (e.key === "ArrowDown" ? 1 : -1) + n) % n; renderSlash(); }
  else if ((e.key === "Enter" || e.key === "Tab") && !e.shiftKey) { e.preventDefault(); e.stopImmediatePropagation(); slashPick(state.slash.items[state.slash.sel]); }
}, true);
