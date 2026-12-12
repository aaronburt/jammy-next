// Settings -> Privacy shield: the details Jammy hides from the cloud model (each with its placeholder) and the ones it
// lets through. Shown only with PRIVACY_SHIELD=on. The list lives on the server (/api/privacy), outside the workspace.
import { privacyShield } from "./config.js";
import { setShieldFacts } from "./shield.js";
import { $ } from "./util.js";

const box = $("privacySettings"), list = $("privacyList"), help = $("privacyHelp"), status = $("pStatus");
const value = $("pValue"), label = $("pLabel");
box.hidden = !privacyShield;

function describe(info) {
  const d = info.detector;
  if (!info.can_save) return "Jammy has nowhere to keep this list. Set JAMMY_DATA_DIR.";
  const base = "Hidden details reach the cloud model as placeholders like {{HOME_ADDRESS}}, and Jammy puts the real ones back here and before tools run. ";
  if (!d || d.detector === null) return base + "Only fixed formats (emails, phone numbers, card and account numbers, postcodes) and the details below are spotted in new messages. Add docker-compose.privacy.yml for the local detector.";
  if (d.ok) return base + "New messages are also checked by OpenAI's Privacy Filter, running locally; anything it doesn't know yet is put to you first.";
  return base + `The local detector isn't ready, so only fixed formats and the details below are checked: ${d.error || "no answer."}`;
}

async function call(method, path, body) {
  const res = await fetch("/api/privacy" + path, {
    method, signal: AbortSignal.timeout(20000),
    ...(body ? { headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) } : {}),
  });
  if (!res.ok) throw new Error((await res.text()) || `Jammy returned ${res.status}.`);
  return res.json();
}

function row(item) {
  const li = document.createElement("li");
  const text = document.createElement("span"); text.className = "privacy-value"; text.textContent = item.value;
  if (item.action === "hide") {
    const name = document.createElement("input");
    name.type = "text"; name.className = "mono privacy-label"; name.value = item.label || ""; name.maxLength = 40;
    name.setAttribute("aria-label", `Placeholder for ${item.value}`);
    name.onchange = () => run(() => call("PUT", `/${item.id}`, { label: name.value }));
    li.append(name, text);
  } else {
    const tag = document.createElement("span"); tag.className = "privacy-allowed"; tag.textContent = "allowed";
    li.append(tag, text);
  }
  if (item.chat_id) {
    const where = document.createElement("small");
    where.textContent = `only in “${item.chat_title || "a deleted chat"}”`;
    const all = document.createElement("button"); all.type = "button"; all.className = "link-btn"; all.textContent = "Hide everywhere";
    all.onclick = () => run(() => call("PUT", `/${item.id}`, { everywhere: true }));
    li.append(where, all);
  }
  const remove = document.createElement("button"); remove.type = "button"; remove.className = "link-btn"; remove.textContent = "Remove";
  remove.setAttribute("aria-label", `Remove ${item.value}`);
  remove.onclick = () => run(() => call("DELETE", `/${item.id}`));
  li.append(remove);
  return li;
}

function render(info) {
  help.textContent = describe(info);
  setShieldFacts(info.facts);
  list.replaceChildren();
  const facts = Array.isArray(info.facts) ? info.facts : [];
  if (!facts.length) { const p = document.createElement("p"); p.className = "help"; p.textContent = "Nothing yet. Teach it below, or answer its cards as you chat."; list.append(p); return; }
  const ul = document.createElement("ul");
  ul.append(...facts.map(row));
  list.append(ul);
}

async function run(action) {
  status.textContent = "";
  try { render(await action()); return true; } catch (e) { status.textContent = e.message || String(e); return false; }
}

export function loadPrivacy() {
  if (!privacyShield) return;
  help.textContent = "Loading…";
  run(() => call("GET", ""));
}

async function add(action) {
  if (value.value.trim().length < 2) { status.textContent = "Type the detail first."; value.focus(); return; }
  if (await run(() => call("POST", "", { value: value.value, label: label.value, action }))) { value.value = ""; label.value = ""; }
}
$("pAdd").onclick = () => add("hide");
$("pAllow").onclick = () => add("allow");
