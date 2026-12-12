// API connections, below the MCP servers: HTTP APIs the agent calls through the Jammy server, which keeps their base
// URL and secret headers and never sends either back (to this page or to the workspace). The form shows them as saved;
// a new URL needs the secret values typed again, so a saved token can't be pointed somewhere new.
import { pairEditor } from "./mcp.js";
import { actionButton, textElement, workField } from "./tools.js";
import { $ } from "./util.js";

const view = $("mcpView"), list = $("connList"), formBox = $("connForm"), status = $("connStatus");
const METHODS = ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE"];
const POLICIES = { writes: "Before anything but a read (GET or HEAD)", always: "Before every call", never: "Never" };
const tested = new Map(), testing = new Set();

async function api(path, init) {
  let response;
  try { response = await fetch("/api/connections" + path, init && { ...init, headers: { "Content-Type": "application/json" } }); }
  catch { throw new Error("I can't reach the Jammy server."); }
  const body = await response.json().catch(() => null);
  if (!response.ok) throw new Error(body?.error || "Jammy returned HTTP " + response.status + ".");
  return body;
}
const send = (path, method, body) => api(path, { method, body: body === undefined ? undefined : JSON.stringify(body) });

function stateChip(connection) {
  const chip = document.createElement("span");
  const result = tested.get(connection.id);
  const [kind, text] = testing.has(connection.id) ? ["run", "testing…"]
    : !connection.enabled ? ["off", "off"]
    : !result ? ["off", "not tested"]
    : result.ok ? ["ok", `works (HTTP ${result.status})`]
    : ["fail", result.status ? `HTTP ${result.status}` : "can't connect"];
  chip.className = "mcp-state chip-" + kind;
  chip.textContent = text;
  return chip;
}

function row(connection, reload, edit) {
  const item = document.createElement("li");
  item.className = "job-row mcp-row" + (connection.enabled ? "" : " is-off");
  const head = document.createElement("div"); head.className = "mcp-head";
  const enable = document.createElement("label"); enable.className = "mcp-enable";
  const toggle = document.createElement("input"); toggle.type = "checkbox"; toggle.checked = connection.enabled;
  toggle.setAttribute("aria-label", `Let Jammy use ${connection.name}`);
  toggle.onchange = async () => {
    status.textContent = "";
    try { await send("/" + connection.id, "PATCH", { enabled: toggle.checked }); } catch (err) { status.textContent = err.message; }
    await reload();
  };
  enable.append(toggle, "On");
  head.append(textElement("strong", connection.name), stateChip(connection), enable);
  const rules = `${connection.methods.join(", ")} under ${connection.paths.join(", ")}`;
  const secrets = connection.headers.length;
  const notes = [`agent calls it ${connection.slug}`, "URL saved", secrets ? `${secrets} secret header${secrets > 1 ? "s" : ""}` : "no secret headers",
    { writes: "asks before anything but GET or HEAD", always: "asks before every call", never: "never asks" }[connection.approval]];
  const target = textElement("small", rules); target.className = "mcp-target";
  item.append(head, target, textElement("small", notes.join(" · ")));
  if (connection.note) { const note = textElement("p", connection.note); note.className = "conn-note"; item.append(note); }
  const result = tested.get(connection.id);
  if (result && !result.ok && !testing.has(connection.id)) {
    const error = textElement("p", result.error || `GET ${result.path} answered HTTP ${result.status}.`); error.className = "mcp-error"; item.append(error);
  }
  const buttons = document.createElement("div"); buttons.className = "job-actions";
  const test = actionButton(testing.has(connection.id) ? "Testing…" : "Test", () => testConnection(connection.id, reload));
  test.disabled = testing.has(connection.id);
  test.title = `Sends GET ${connection.paths[0] || "/"} with the saved secrets`;
  const remove = actionButton("Delete", async () => {
    if (!remove.dataset.sure) {
      remove.dataset.sure = "1"; remove.textContent = "Delete connection?";
      setTimeout(() => { delete remove.dataset.sure; remove.textContent = "Delete"; }, 4000);
      return;
    }
    status.textContent = "";
    try { await send("/" + connection.id, "DELETE"); tested.delete(connection.id); } catch (err) { status.textContent = err.message; }
    await reload();
  });
  buttons.append(test, actionButton("Edit", () => edit(connection)), remove);
  for (const b of buttons.children) b.setAttribute("aria-label", b.textContent + ": " + connection.name);
  item.append(buttons);
  return item;
}

async function testConnection(id, reload) {
  testing.add(id);
  status.textContent = "";
  await reload();
  try { tested.set(id, await send(`/${id}/test`, "POST")); } catch (err) { status.textContent = err.message; }
  testing.delete(id);
  await reload();
}

function connectionForm(connection, done, cancel) {
  const editing = !!connection.id;
  const form = document.createElement("form");
  form.className = "task-form job-form mcp-form";
  const name = document.createElement("input"); name.type = "text"; name.required = true; name.maxLength = 80; name.value = connection.name || "";
  name.placeholder = "Home Assistant";
  const url = document.createElement("input"); url.type = "url"; url.className = "mono"; url.spellcheck = false; url.maxLength = 2000;
  url.autocomplete = "off"; url.required = !editing;
  url.placeholder = editing ? "Saved. Type a new URL to replace it" : "http://192.168.1.20:8123";
  const urlField = workField("connUrl", "Base URL", url);
  const urlHelp = textElement("small", editing
    ? "Never shown again once saved. A new URL needs the header values below typed again."
    : "Kept on Jammy's server and never shown again, to you or the agent. Jammy's server makes the calls, so it must be able to reach this address.");
  urlHelp.className = "help"; urlField.append(urlHelp);
  const headers = pairEditor("headers", connection.headers || []);
  headers.querySelector(".mcp-pairs-title").textContent = "Secret headers";
  const note = document.createElement("textarea"); note.maxLength = 2000; note.value = connection.note || "";
  note.placeholder = "My house. GET /api/states lists every entity; POST /api/services/<domain>/<service> with {\"entity_id\": …} switches things.";
  const noteField = workField("connNote", "Note for the agent", note);
  const noteHelp = textElement("small", "What this API is and how to use it. The agent sees this, so keep secrets out of it.");
  noteHelp.className = "help"; noteField.append(noteHelp);
  const methods = document.createElement("div"); methods.className = "conn-methods"; methods.setAttribute("role", "group");
  methods.setAttribute("aria-labelledby", "connMethodsTitle");
  const methodsTitle = textElement("span", "Methods it may use"); methodsTitle.id = "connMethodsTitle"; methodsTitle.className = "mcp-pairs-title";
  const chosen = new Set(connection.methods || ["GET"]);
  for (const method of METHODS) {
    const label = document.createElement("label");
    const box = document.createElement("input"); box.type = "checkbox"; box.value = method; box.checked = chosen.has(method);
    label.append(box, method);
    methods.append(label);
  }
  const methodsField = document.createElement("div"); methodsField.className = "field"; methodsField.append(methodsTitle, methods);
  const paths = document.createElement("textarea"); paths.className = "mono conn-paths"; paths.spellcheck = false;
  paths.value = (connection.paths || ["/"]).join("\n"); paths.placeholder = "/api/";
  const pathsField = workField("connPaths", "Paths it may call", paths);
  const pathsHelp = textElement("small", "One per line. /api/ allows /api/states and anything else under it; / allows every path.");
  pathsHelp.className = "help"; pathsField.append(pathsHelp);
  const approval = document.createElement("select");
  for (const [key, label] of Object.entries(POLICIES)) approval.add(new Option(label, key));
  approval.value = connection.approval || "writes";
  const approvalField = workField("connApproval", "Ask before a call", approval);
  const approvalHelp = textElement("small", "Jammy's server checks this itself, so the agent can't get round it. Scheduled jobs wait for your answer like any other approval.");
  approvalHelp.className = "help"; approvalField.append(approvalHelp);
  const submit = actionButton(editing ? "Save changes" : "Add connection", null, true); submit.type = "submit";
  form.append(workField("connName", "Name", name), urlField, headers, noteField, methodsField, pathsField, approvalField, submit);
  if (editing) form.append(actionButton("Cancel", cancel));
  form.onsubmit = async (e) => {
    e.preventDefault();
    status.textContent = "";
    const body = {
      name: name.value, note: note.value, approval: approval.value, headers: headers.read(),
      methods: [...methods.querySelectorAll("input:checked")].map((box) => box.value),
      paths: paths.value.split("\n").map((line) => line.trim()).filter(Boolean),
    };
    if (url.value.trim()) body.url = url.value.trim();
    submit.disabled = true;
    try {
      const saved = editing ? await send("/" + connection.id, "PATCH", body) : await send("", "POST", body);
      await done(saved);
    } catch (err) { status.textContent = err.message; }
    finally { submit.disabled = false; }
  };
  return form;
}

async function show() {
  status.textContent = "";
  const showForm = (connection) => {
    const form = connectionForm(connection, async (saved) => {
      showForm({});
      // A new or changed connection is tested straight away.
      tested.delete(saved.id);
      if (saved.enabled) await testConnection(saved.id, load); else await load();
    }, () => showForm({}));
    formBox.replaceChildren(textElement("h3", connection.id ? "Edit " + connection.name : "Add an API connection"), form);
    if (connection.id) form.querySelector("input").focus();
  };
  const load = async () => {
    let data;
    try { data = await api(""); }
    catch (err) { list.replaceChildren(textElement("p", err.message)); formBox.replaceChildren(); return false; }
    if (!data.connections.length) list.replaceChildren(textElement("p", "No API connections yet."));
    else {
      const items = document.createElement("ul"); items.className = "task-list job-list";
      for (const connection of data.connections) items.append(row(connection, load, showForm));
      list.replaceChildren(items);
    }
    if (!data.can_save) list.append(textElement("p", "Set JAMMY_DATA_DIR so Jammy can save connections."));
    return true;
  };
  if (await load()) showForm({});
}

view.addEventListener("jammy:shown", show);
