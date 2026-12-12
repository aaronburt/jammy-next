// The MCP tab: servers Jammy's agent can use tools from. The list is kept by the Jammy server (so it applies on every
// device and to scheduled jobs) and the workspace connects to the enabled servers for each reply. Header and environment
// values are secrets: the server never sends them back, so the form shows them as saved and keeps them unless replaced.
import { open } from "./history.js";
import { renderAll } from "./render.js";
import { closeNav } from "./settings.js";
import { state } from "./state.js";
import { actionButton, textElement, workField } from "./tools.js";
import { $, isPhone } from "./util.js";

const view = $("mcpView"), list = $("mcpList"), formBox = $("mcpForm"), status = $("mcpStatus");
const TRANSPORTS = { http: "URL (streamable HTTP)", sse: "URL (SSE, for older servers)", stdio: "Command run in the workspace (stdio)" };
const POLICIES = { risky: "Follow shell safety (when the risk check flags the call)", always: "Before every call", never: "Never" };
const testing = new Set(), openTools = new Set();

async function api(path, init) {
  let response;
  try { response = await fetch("/api/mcp" + path, init && { ...init, headers: { "Content-Type": "application/json" } }); }
  catch { throw new Error("I can't reach the Jammy server."); }
  const body = await response.json().catch(() => null);
  if (!response.ok) throw new Error(body?.error || "Jammy returned HTTP " + response.status + ".");
  return body;
}
const send = (path, method, body) => api(path, { method, body: body === undefined ? undefined : JSON.stringify(body) });

function policyNote(server) {
  if (server.approval !== "risky") return "Asks: " + POLICIES[server.approval].toLowerCase();
  return { auto: "Follows shell safety: Auto blocks risky calls without asking",
    approval: "Asks when the risk check flags a call" }[state.safety?.mode]
    || "Asks when the risk check flags a call (the check is Off, so calls run without asking)";
}

function stateChip(server) {
  const chip = document.createElement("span");
  const usable = (server.tools || []).filter((t) => t.usable);
  const on = usable.filter((t) => !server.disabled_tools.includes(t.name)).length;
  const [kind, text] = testing.has(server.id) ? ["run", "testing…"]
    : !server.enabled ? ["off", "off"]
    : server.error ? ["fail", "can't connect"]
    : server.tools ? ["ok", `${on} of ${usable.length} tools on`]
    : ["off", "not tested"];
  chip.className = "mcp-state chip-" + kind;
  chip.textContent = text;
  return chip;
}

function toolList(server, reload) {
  const box = document.createElement("details");
  box.className = "mcp-tools";
  box.open = openTools.has(server.id);
  box.ontoggle = () => { if (box.open) openTools.add(server.id); else openTools.delete(server.id); };
  const tools = server.tools || [];
  const summary = document.createElement("summary");
  summary.textContent = tools.length ? `Tools (${tools.length})` : "No tools";
  box.append(summary);
  const items = document.createElement("ul");
  for (const tool of tools) {
    const item = document.createElement("li");
    const label = document.createElement("label");
    const box2 = document.createElement("input"); box2.type = "checkbox";
    box2.checked = tool.usable && !server.disabled_tools.includes(tool.name);
    box2.disabled = !tool.usable || !server.enabled;
    box2.setAttribute("aria-label", `Let Jammy use ${tool.name}`);
    box2.onchange = async () => {
      const off = new Set(server.disabled_tools);
      if (box2.checked) off.delete(tool.name); else off.add(tool.name);
      status.textContent = "";
      try { await send("/" + server.id, "PATCH", { disabled_tools: [...off] }); } catch (err) { status.textContent = err.message; }
      await reload();
    };
    const text = document.createElement("span");
    const code = textElement("code", tool.name); code.title = server.prefix + tool.name;
    text.append(code);
    if (tool.read_only) { const chip = textElement("span", "read-only"); chip.className = "mcp-tag"; text.append(chip); }
    if (!tool.usable) { const chip = textElement("span", "name too long"); chip.className = "mcp-tag warn"; chip.title = "Model providers take tool names of up to 64 letters, digits, _ and -."; text.append(chip); }
    if (tool.description) text.append(textElement("small", tool.description));
    label.append(box2, text);
    item.append(label);
    items.append(item);
  }
  box.append(items);
  return box;
}

function serverRow(server, reload, edit) {
  const row = document.createElement("li");
  row.className = "job-row mcp-row" + (server.enabled ? "" : " is-off");
  const head = document.createElement("div"); head.className = "mcp-head";
  const enable = document.createElement("label"); enable.className = "mcp-enable";
  const toggle = document.createElement("input"); toggle.type = "checkbox"; toggle.checked = server.enabled;
  toggle.setAttribute("aria-label", `Use ${server.name}`);
  toggle.onchange = async () => {
    status.textContent = "";
    try { await send("/" + server.id, "PATCH", { enabled: toggle.checked }); } catch (err) { status.textContent = err.message; }
    await reload();
  };
  enable.append(toggle, "On");
  head.append(textElement("strong", server.name), stateChip(server), enable);
  const target = textElement("small", server.transport === "stdio" ? server.command : server.url);
  target.className = "mcp-target";
  const secrets = server.transport === "stdio" ? server.env : server.headers;
  const notes = [server.transport === "stdio" ? "stdio" : server.transport.toUpperCase(), `tools are ${server.prefix}*`, policyNote(server)];
  if (secrets.length) notes.push(`${secrets.length} saved ${server.transport === "stdio" ? "variable" : "header"}${secrets.length > 1 ? "s" : ""}`);
  row.append(head, target, textElement("small", notes.join(" · ")));
  if (server.error && !testing.has(server.id)) { const error = textElement("p", server.error); error.className = "mcp-error"; row.append(error); }
  if (server.tools?.length) row.append(toolList(server, reload));
  const buttons = document.createElement("div"); buttons.className = "job-actions";
  const test = actionButton(testing.has(server.id) ? "Testing…" : "Test connection", () => testServer(server.id, reload));
  test.disabled = testing.has(server.id);
  const remove = actionButton("Delete", async () => {
    if (!remove.dataset.sure) {
      remove.dataset.sure = "1"; remove.textContent = "Delete server?";
      setTimeout(() => { delete remove.dataset.sure; remove.textContent = "Delete"; }, 4000);
      return;
    }
    status.textContent = "";
    try { await send("/" + server.id, "DELETE"); } catch (err) { status.textContent = err.message; }
    await reload();
  });
  buttons.append(test, actionButton("Edit", () => edit(server)), remove);
  for (const b of buttons.children) b.setAttribute("aria-label", b.textContent + ": " + server.name);
  row.append(buttons);
  return row;
}

async function testServer(id, reload) {
  testing.add(id);
  status.textContent = "";
  await reload();
  try { await send(`/${id}/test`, "POST"); } catch (err) { status.textContent = err.message; }
  testing.delete(id);
  await reload();
}

// Rows of name and value for headers (URL servers) or environment variables (stdio servers).
export function pairEditor(kind, saved) {
  const box = document.createElement("div"); box.className = "field mcp-pairs";
  const title = textElement("span", kind === "headers" ? "Headers" : "Environment variables");
  title.className = "mcp-pairs-title";
  const rows = document.createElement("div"); rows.className = "mcp-pair-rows";
  const add = (name = "", stored = false) => {
    const row = document.createElement("div"); row.className = "mcp-pair";
    const key = document.createElement("input"); key.type = "text"; key.className = "mono"; key.value = name; key.spellcheck = false;
    key.placeholder = kind === "headers" ? "Authorization" : "API_TOKEN";
    key.setAttribute("aria-label", kind === "headers" ? "Header name" : "Variable name");
    const value = document.createElement("input"); value.type = "password"; value.autocomplete = "off"; value.className = "mono";
    value.placeholder = stored ? "Saved. Type to replace" : kind === "headers" ? "Bearer …" : "value";
    value.setAttribute("aria-label", (kind === "headers" ? "Header value" : "Variable value") + (stored ? " (saved, leave blank to keep)" : ""));
    row.dataset.stored = stored ? name : "";
    const drop = document.createElement("button"); drop.type = "button"; drop.className = "icon-btn";
    drop.setAttribute("aria-label", "Remove"); drop.innerHTML = '<svg width="16" height="16" aria-hidden="true"><use href="#i-x"/></svg>';
    drop.onclick = () => row.remove();
    row.append(key, value, drop);
    rows.append(row);
    return key;
  };
  for (const pair of saved) add(pair.name, true);
  const more = actionButton(kind === "headers" ? "Add header" : "Add variable", () => add().focus());
  more.classList.add("mcp-add-pair");
  box.append(title, rows, more);
  box.read = () => [...rows.children].map((row) => {
    const [key, value] = row.querySelectorAll("input");
    const name = key.value.trim();
    if (!name) return null;
    // A saved value that wasn't retyped is kept by the server; it is never sent back here.
    return value.value || row.dataset.stored !== name ? { name, value: value.value || undefined } : { name };
  }).filter(Boolean);
  return box;
}

function serverForm(server, done, cancel) {
  const form = document.createElement("form");
  form.className = "task-form job-form mcp-form";
  const name = document.createElement("input"); name.type = "text"; name.required = true; name.maxLength = 80; name.value = server.name || "";
  name.placeholder = "Home Assistant";
  const transport = document.createElement("select");
  for (const [key, label] of Object.entries(TRANSPORTS)) transport.add(new Option(label, key));
  transport.value = server.transport || "http";
  const url = document.createElement("input"); url.type = "url"; url.className = "mono"; url.spellcheck = false; url.maxLength = 2000;
  url.value = server.url || ""; url.placeholder = "https://example.com/mcp";
  const command = document.createElement("input"); command.type = "text"; command.className = "mono"; command.spellcheck = false; command.maxLength = 4000;
  command.value = server.command || ""; command.placeholder = "npx -y @modelcontextprotocol/server-everything";
  const urlField = workField("mcpUrl", "Server URL", url);
  const commandField = workField("mcpCommand", "Command", command);
  const commandHelp = textElement("small", "Runs as the agent user in the workspace container, in /workspace. Install what it needs there first, or use npx or uvx.");
  commandHelp.className = "help"; commandField.append(commandHelp);
  const headers = pairEditor("headers", server.headers || []);
  const env = pairEditor("env", server.env || []);
  const approval = document.createElement("select");
  for (const [key, label] of Object.entries(POLICIES)) approval.add(new Option(label, key));
  approval.value = server.approval || "risky";
  const approvalField = workField("mcpApproval", "Ask before a tool call", approval);
  const approvalHelp = textElement("small", "");
  approvalHelp.className = "help"; approvalField.append(approvalHelp);
  const explain = () => {
    approvalHelp.textContent = {
      risky: "Each call is rated like a shell command while shell safety (in the model menu) is on. With Approval, risky ones wait for you; with Auto, they are blocked without asking. Read-only tools pass without a check.",
      always: "Every call waits for your Approve or Deny. Scheduled jobs can't use this server's tools, since nobody is there to answer.",
      never: "Calls run without asking. Only for servers you fully trust.",
    }[approval.value];
  };
  approval.onchange = explain; explain();
  const swap = () => {
    const stdio = transport.value === "stdio";
    urlField.hidden = headers.hidden = stdio;
    commandField.hidden = env.hidden = !stdio;
    url.required = !stdio; command.required = stdio;
  };
  transport.onchange = swap; swap();
  const secretsHelp = textElement("small", "Put tokens and keys in headers or variables, not in the URL or command. Jammy keeps them on its server and never shows them again.");
  secretsHelp.className = "help mcp-secrets-help";
  const submit = actionButton(server.id ? "Save changes" : "Add server", null, true); submit.type = "submit";
  form.append(workField("mcpName", "Name", name), workField("mcpTransport", "Connect with", transport), urlField, commandField,
    headers, env, secretsHelp, approvalField, submit);
  if (server.id) form.append(actionButton("Cancel", cancel));
  form.onsubmit = async (e) => {
    e.preventDefault();
    status.textContent = "";
    const body = { name: name.value, transport: transport.value, url: url.value, command: command.value, approval: approval.value, headers: headers.read(), env: env.read() };
    submit.disabled = true;
    try {
      const saved = server.id ? await send("/" + server.id, "PATCH", body) : await send("", "POST", body);
      await done(saved);
    } catch (err) { status.textContent = err.message; }
    finally { submit.disabled = false; }
  };
  return form;
}

export async function showMcp({ push = true } = {}) {
  if (push && location.hash !== "#mcp") {
    const url = new URL(location.href);
    url.hash = "mcp";
    history.pushState(history.state, "", url);
  }
  state.view = "mcp";
  renderAll();
  if (isPhone()) closeNav();
  status.textContent = "";
  const showForm = (server) => {
    const form = serverForm(server, async (saved) => {
      showForm({});
      view.scrollTop = 0;
      // A new or changed connection is tested straight away, so its tools show up.
      if (saved && !saved.tools && saved.enabled) await testServer(saved.id, load); else await load();
    }, () => showForm({}));
    formBox.replaceChildren(textElement("h2", server.id ? "Edit " + server.name : "Add a server"), form);
    if (server.id) form.querySelector("input").focus();
  };
  const load = async () => {
    let data;
    try { data = await api(""); }
    catch (err) { list.replaceChildren(textElement("p", err.message)); formBox.replaceChildren(); return false; }
    const heading = textElement("h2", "Your servers");
    if (!data.servers.length) list.replaceChildren(heading, textElement("p", "No MCP servers yet. Add one with the form: a URL for a remote server, or a command for one that runs in the workspace."));
    else {
      const items = document.createElement("ul"); items.className = "task-list job-list";
      for (const server of data.servers) items.append(serverRow(server, load, showForm));
      list.replaceChildren(heading, items);
    }
    if (!data.can_save) list.append(textElement("p", "Set JAMMY_DATA_DIR so Jammy can save MCP servers."));
    return true;
  };
  if (await load()) showForm({});
  // The API connections below the servers (connections.js).
  view.dispatchEvent(new Event("jammy:shown"));
}

$("mcpTab").onclick = () => { if (state.view === "mcp") open(state.activeId); else showMcp().then(() => view.focus({ preventScroll: true })); };
