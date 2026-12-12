// Secrets, below the MCP servers: values the agent's scripts use as environment variables without the agent ever
// seeing them. The Jammy server keeps them and never sends a value back, to this page or to the workspace; the form
// shows each as saved and keeps it unless replaced. Below them, the scripts the user trusts to run without asking.
import { actionButton, textElement, workField } from "./tools.js";
import { $ } from "./util.js";

const view = $("mcpView"), list = $("secretsList"), formBox = $("secretsForm"), scriptsBox = $("scriptsList"), status = $("secretsStatus");

async function api(path, init) {
  let response;
  try { response = await fetch("/api/secrets" + path, init && { ...init, headers: { "Content-Type": "application/json" } }); }
  catch { throw new Error("I can't reach the Jammy server."); }
  const body = await response.json().catch(() => null);
  if (!response.ok) throw new Error(body?.error || "Jammy returned HTTP " + response.status + ".");
  return body;
}
const send = (path, method, body) => api(path, { method, body: body === undefined ? undefined : JSON.stringify(body) });

function confirmButton(label, sure, action) {
  const button = actionButton(label, async () => {
    if (!button.dataset.sure) {
      button.dataset.sure = "1"; button.textContent = sure;
      setTimeout(() => { delete button.dataset.sure; button.textContent = label; }, 4000);
      return;
    }
    await action();
  });
  return button;
}

function secretRow(secret, reload, edit) {
  const item = document.createElement("li");
  item.className = "job-row mcp-row";
  const head = document.createElement("div"); head.className = "mcp-head";
  const name = textElement("code", "$" + secret.name); name.className = "secret-name";
  const chip = textElement("span", "saved"); chip.className = "mcp-state chip-ok";
  head.append(name, chip);
  item.append(head);
  if (secret.note) item.append(textElement("small", secret.note));
  const buttons = document.createElement("div"); buttons.className = "job-actions";
  buttons.append(actionButton("Replace value", () => edit(secret)), confirmButton("Delete", "Delete secret?", async () => {
    status.textContent = "";
    try { await send("/" + encodeURIComponent(secret.name), "DELETE"); } catch (err) { status.textContent = err.message; }
    await reload();
  }));
  for (const b of buttons.children) b.setAttribute("aria-label", b.textContent + ": " + secret.name);
  item.append(buttons);
  return item;
}

function scriptRow(script, reload) {
  const item = document.createElement("li");
  item.className = "job-row mcp-row";
  const head = document.createElement("div"); head.className = "mcp-head";
  head.append(textElement("strong", script.name || "Unnamed script"));
  item.append(head);
  const when = script.last_run ? "last run " + new Date(script.last_run * 1000).toLocaleString([], { dateStyle: "medium", timeStyle: "short" }) : "not run since you trusted it";
  item.append(textElement("small", `uses ${script.secrets.map((n) => "$" + n).join(", ") || "no secrets"} · ${when}`));
  const body = document.createElement("details"); body.className = "mcp-tools";
  const summary = document.createElement("summary"); summary.textContent = "Script";
  const pre = textElement("pre", script.script); pre.className = "conn-script";
  body.append(summary, pre);
  item.append(body);
  const buttons = document.createElement("div"); buttons.className = "job-actions";
  const forget = confirmButton("Stop trusting", "Ask again next time?", async () => {
    status.textContent = "";
    try { await send("/scripts/" + script.hash, "DELETE"); } catch (err) { status.textContent = err.message; }
    await reload();
  });
  forget.setAttribute("aria-label", "Stop trusting: " + (script.name || "unnamed script"));
  buttons.append(forget);
  item.append(buttons);
  return item;
}

function secretForm(secret, done, cancel) {
  const editing = !!secret.name;
  const form = document.createElement("form");
  form.className = "task-form job-form mcp-form";
  const name = document.createElement("input"); name.type = "text"; name.className = "mono"; name.spellcheck = false; name.maxLength = 64;
  name.required = true; name.value = secret.name || ""; name.placeholder = "HA_TOKEN"; name.disabled = editing; name.autocapitalize = "characters";
  name.oninput = () => { const at = name.selectionStart; name.value = name.value.toUpperCase().replace(/[^A-Z0-9_]/g, "_"); name.setSelectionRange(at, at); };
  const nameField = workField("secretName", "Name", name);
  const nameHelp = textElement("small", "Scripts use it as an environment variable, such as $HA_TOKEN. The agent sees the name, never the value.");
  nameHelp.className = "help"; nameField.append(nameHelp);
  const value = document.createElement("input"); value.type = "password"; value.className = "mono"; value.autocomplete = "off"; value.spellcheck = false;
  value.required = !editing; value.placeholder = editing ? "Type the new value" : "The key, token or address";
  const valueField = workField("secretValue", editing ? "New value" : "Value", value);
  const valueHelp = textElement("small", "Kept on Jammy's server and never shown again, to you or the agent.");
  valueHelp.className = "help"; valueField.append(valueHelp);
  const note = document.createElement("input"); note.type = "text"; note.maxLength = 500; note.value = secret.note || "";
  note.placeholder = "Home Assistant long-lived token; HA_URL is its address";
  const noteField = workField("secretNote", "Note for the agent", note);
  const noteHelp = textElement("small", "What it's for. The agent sees this, so keep the value out of it.");
  noteHelp.className = "help"; noteField.append(noteHelp);
  const submit = actionButton(editing ? "Save" : "Add secret", null, true); submit.type = "submit";
  form.append(nameField, valueField, noteField, submit);
  if (editing) form.append(actionButton("Cancel", cancel));
  form.onsubmit = async (e) => {
    e.preventDefault();
    status.textContent = "";
    submit.disabled = true;
    try {
      if (editing) await send("/" + encodeURIComponent(secret.name), "PATCH", { value: value.value || undefined, note: note.value });
      else await send("", "POST", { name: name.value, value: value.value, note: note.value });
      await done();
    } catch (err) { status.textContent = err.message; }
    finally { submit.disabled = false; }
  };
  return form;
}

async function show() {
  status.textContent = "";
  const showForm = (secret) => {
    const form = secretForm(secret, async () => { showForm({}); await load(); }, () => showForm({}));
    formBox.replaceChildren(textElement("h3", secret.name ? "Change $" + secret.name : "Add a secret"), form);
    if (secret.name) form.querySelector("#secretValue").focus();
  };
  const load = async () => {
    let data;
    try { data = await api(""); }
    catch (err) { list.replaceChildren(textElement("p", err.message)); formBox.replaceChildren(); scriptsBox.replaceChildren(); return false; }
    const parts = [];
    if (!data.runner) {
      const warn = textElement("p", "The runner container isn't set up, so scripts can't use secrets yet. Set RUNNER_TOKEN in .env and run docker compose up -d.");
      warn.className = "mcp-error"; parts.push(warn);
    }
    if (!data.secrets.length) parts.push(textElement("p", "No secrets yet."));
    else {
      const items = document.createElement("ul"); items.className = "task-list job-list";
      for (const secret of data.secrets) items.append(secretRow(secret, load, showForm));
      parts.push(items);
    }
    if (!data.can_save) parts.push(textElement("p", "Set JAMMY_DATA_DIR so Jammy can save secrets."));
    list.replaceChildren(...parts);
    if (data.scripts.length) {
      const items = document.createElement("ul"); items.className = "task-list job-list";
      for (const script of data.scripts) items.append(scriptRow(script, load));
      scriptsBox.replaceChildren(textElement("h3", "Trusted scripts"),
        textElement("p", "These run without asking when the agent sends them exactly as they are. Any change asks again."), items);
    } else scriptsBox.replaceChildren();
    return true;
  };
  if (await load()) showForm({});
}

view.addEventListener("jammy:shown", show);
