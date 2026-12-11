// The Memory tab: the notes in the workspace's /memory folder that Jammy keeps across chats. It lists them with their
// descriptions, shows which ones were saved automatically from a quiet chat (and which chat), and edits, adds and
// deletes them. The agent sees a change on its next reply. The server reads each chat once it has gone quiet and saves
// what is worth keeping (MEMORY_DIGEST_MINUTES and MEMORY_MODEL in .env); the latest of those reads are listed too.
import { open } from "./history.js";
import { renderAll } from "./render.js";
import { closeNav } from "./settings.js";
import { state } from "./state.js";
import { actionButton, textElement, workField } from "./tools.js";
import { sizeText } from "./files.js";
import { $, isPhone } from "./util.js";

const view = $("memoryView"), summary = $("memorySummary"), list = $("memoryList"), recentBox = $("memoryRecent"), formBox = $("memoryForm"), status = $("memoryStatus");
const NAME = /^[a-z0-9][a-z0-9-]{0,63}$/;
const MAX_DESCRIPTION = 200, MAX_CONTENT = 20000;

const when = (ms) => new Date(ms).toLocaleString([], { day: "numeric", month: "short", hour: "2-digit", minute: "2-digit" });

async function api(path = "", method = "GET", body) {
  let response;
  try {
    response = await fetch("/api/memory" + path, { method, headers: body ? { "Content-Type": "application/json" } : {}, body: body ? JSON.stringify(body) : undefined });
  } catch { throw new Error("I can't reach the Jammy server."); }
  if (!response.ok) {
    const text = (await response.text().catch(() => "")).trim();
    throw new Error(text && text.length < 500 && !text.startsWith("<") ? text : "Jammy returned HTTP " + response.status + ".");
  }
  return response.json();
}

function chatLink(id, title) {
  const link = document.createElement("a");
  link.href = "#chat=" + encodeURIComponent(id); link.textContent = title || "a chat";
  link.onclick = (e) => {
    e.preventDefault();
    if (state.convs.some((c) => c.id === id)) open(id); else status.textContent = "That chat has been deleted.";
  };
  return link;
}

// Delete needs a second press.
function deleteButton(label, confirm, action) {
  const button = actionButton(label, async () => {
    if (!button.dataset.sure) {
      button.dataset.sure = "1"; button.textContent = confirm;
      setTimeout(() => { if (button.isConnected) { delete button.dataset.sure; button.textContent = label; } }, 4000);
      return;
    }
    button.disabled = true;
    await action();
  });
  return button;
}

function memoryRow(memory, reload, edit) {
  const row = document.createElement("li");
  row.className = "job-row memory-row";
  const head = document.createElement("div"); head.className = "mcp-head";
  head.append(textElement("strong", memory.name));
  if (memory.auto) { const chip = textElement("span", "auto-saved"); chip.className = "mcp-tag memory-auto"; head.append(chip); }
  head.append(textElement("small", sizeText(memory.size) + " · " + when(memory.modified)));
  row.append(head);
  if (memory.description) row.append(textElement("small", memory.description));
  if (memory.auto) {
    const from = document.createElement("small"); from.className = "file-chats";
    from.append("Saved from ", chatLink(memory.auto.chat_id, memory.auto.title), " after it went quiet.");
    row.append(from);
  }
  const body = document.createElement("details"); body.className = "mcp-tools memory-body";
  const label = textElement("summary", "Show");
  const text = document.createElement("pre");
  body.append(label, text);
  body.ontoggle = async () => {
    if (!body.open || text.dataset.loaded) return;
    text.textContent = "Loading…";
    try { text.textContent = (await api("/" + memory.name)).content; text.dataset.loaded = "1"; }
    catch (err) { text.textContent = err.message; }
  };
  row.append(body);
  const buttons = document.createElement("div"); buttons.className = "job-actions";
  const remove = deleteButton("Delete", "Delete memory?", async () => {
    status.textContent = "";
    try { await api("/" + memory.name, "DELETE"); } catch (err) { status.textContent = err.message; }
    await reload();
  });
  buttons.append(actionButton("Edit", () => edit(memory)), remove);
  for (const b of buttons.children) b.setAttribute("aria-label", b.textContent + ": " + memory.name);
  row.append(buttons);
  return row;
}

function memoryForm(memory, done, cancel) {
  const form = document.createElement("form");
  form.className = "task-form job-form";
  const editing = Boolean(memory.name);
  const name = document.createElement("input"); name.type = "text"; name.className = "mono"; name.required = true; name.maxLength = 64;
  name.pattern = NAME.source.slice(1, -1); name.spellcheck = false; name.placeholder = "user-preferences"; name.value = memory.name || "";
  name.readOnly = editing;
  const description = document.createElement("input"); description.type = "text"; description.required = true; description.maxLength = MAX_DESCRIPTION;
  description.placeholder = "How the user likes answers"; description.value = memory.description || "";
  const content = document.createElement("textarea"); content.required = true; content.maxLength = MAX_CONTENT; content.className = "memory-content";
  content.value = memory.content || ""; content.placeholder = "- Short answers, no emoji";
  const nameField = workField("memoryName", "Name", name);
  if (!editing) {
    const help = textElement("small", "Lowercase letters, digits and dashes. A name that exists already is replaced.");
    help.className = "help"; nameField.append(help);
  }
  const descriptionField = workField("memoryDescription", "When it is worth reading", description);
  const descriptionHelp = textElement("small", "One line. Jammy sees it in the memory index on every reply.");
  descriptionHelp.className = "help"; descriptionField.append(descriptionHelp);
  const submit = actionButton(editing ? "Save changes" : "Add memory", null, true); submit.type = "submit";
  form.append(nameField, descriptionField, workField("memoryContent", "Memory", content), submit);
  if (editing) form.append(actionButton("Cancel", cancel));
  form.onsubmit = async (e) => {
    e.preventDefault();
    status.textContent = "";
    submit.disabled = true;
    try { await done(await api("/" + name.value, "PUT", { description: description.value, content: content.value })); }
    catch (err) { status.textContent = err.message; }
    finally { submit.disabled = false; }
  };
  return form;
}

function recentList(recent) {
  if (!recent.length) return [];
  const items = document.createElement("ul"); items.className = "task-list job-list";
  for (const read of recent) {
    const row = document.createElement("li"); row.className = "job-row";
    const head = document.createElement("div"); head.className = "mcp-head";
    head.append(chatLink(read.chat_id, read.title), textElement("small", when(read.at) + (read.model ? " · " + read.model : "")));
    row.append(head);
    if (read.saved.length) {
      const names = read.saved.map((s) => s.name + (s.updated ? " (updated)" : "")).join(", ");
      row.append(textElement("small", "Saved " + names));
    }
    if (read.error) { const error = textElement("p", read.error); error.className = "mcp-error"; row.append(error); }
    items.append(row);
  }
  return [textElement("h2", "Latest auto-saves"), items];
}

export async function showMemory({ push = true } = {}) {
  if (push && location.hash !== "#memory") {
    const url = new URL(location.href);
    url.hash = "memory";
    history.pushState(history.state, "", url);
  }
  state.view = "memory";
  renderAll();
  if (isPhone()) closeNav();
  status.textContent = "";
  const showForm = async (memory) => {
    if (memory.name && memory.content === undefined) {
      try { memory = await api("/" + memory.name); } catch (err) { status.textContent = err.message; return; }
    }
    const form = memoryForm(memory, async () => { await showForm({}); await load(); }, () => showForm({}));
    formBox.replaceChildren(textElement("h2", memory.name ? "Edit " + memory.name : "Add a memory"), form);
    if (memory.name) form.querySelector("input:not([readonly])").focus();
  };
  const load = async () => {
    let data;
    try { data = await api(); }
    catch (err) { summary.replaceChildren(); recentBox.replaceChildren(); list.replaceChildren(textElement("p", err.message)); formBox.replaceChildren(); return false; }
    const auto = data.auto || {};
    summary.replaceChildren(textElement("p", auto.enabled
      ? `Jammy reads each chat once it has been quiet for ${auto.idle_minutes} minute${auto.idle_minutes === 1 ? "" : "s"} and saves the key facts here, using ${data.digest_model}. Discord and scheduled-job chats are left out.`
      : "Auto-saving from quiet chats is off. Set MEMORY_DIGEST_MINUTES in .env to turn it on."));
    const heading = textElement("h2", "Your memories");
    if (!data.memories.length) list.replaceChildren(heading, textElement("p", "No memories yet. Jammy saves them as you chat, or add one with the form."));
    else {
      const items = document.createElement("ul"); items.className = "task-list job-list";
      for (const memory of data.memories) items.append(memoryRow(memory, load, showForm));
      list.replaceChildren(heading, items);
    }
    recentBox.replaceChildren(...recentList(data.recent || []));
    return true;
  };
  if (await load()) await showForm({});
}

$("memoryTab").onclick = () => { if (state.view === "memory") open(state.activeId); else showMemory().then(() => view.focus({ preventScroll: true })); };
$("memoryBtn").onclick = () => { $("chatTools").open = false; showMemory().then(() => view.focus({ preventScroll: true })); };
