// The model picker and reasoning effort. The model button in the composer opens a menu with the models the LiteLLM proxy lists
// (GET /api/models) and the effort. With effort on Auto the router names one for the chat, and without a router (or
// an answer from it) the server uses medium. The choices are kept per device in `settings.model` ("" is the server default,
// MODEL_NAME in .env) and `settings.effort`, and the server sends them with each reply. Starred models (favourites) are
// kept on the server, so every device shares them.
//
// With auto routing on (ROUTER_MODEL and ROUTES in .env), the default is "Auto": the workspace's router picks a model
// on a chat's first reply and the chat keeps it (`routed` on its replies). The button shows the pick for the open chat.
// The menu also holds the shell safety mode (safety.js runs that row); the button shows it as a small shield.
// A model chosen here always wins over the router. The button always names the model that will answer (short name, as
// on the reply label): the picked one, the router's pick, "Auto" before the router has picked, or the server default.
import { backend } from "./config.js";
import { input } from "./dom.js";
import { active, persist, settings, state } from "./state.js";
import { $ } from "./util.js";

export const EFFORTS = ["low", "medium", "high"];
const FILTER_FROM = 8;

const button = $("modelBtn"), label = $("modelLabel"), menu = $("modelMenu"), list = $("modelList"), filter = $("modelFilter");
const more = $("modelMore"), note = $("modelNote"), efforts = $("efforts");
let info = null, loading = null, problem = "";

const shortName = (name) => name.split("/").pop();
const chosenEffort = () => (EFFORTS.includes(settings.effort) ? settings.effort : "");

// The models from the proxy, fetched once a page load (and again after a failure). A saved model the proxy no longer
// lists (such as a name typed in the old Settings → Model field) goes back to the server default.
export function loadModels(force = false) {
  if (!backend) return Promise.resolve(null);
  if (loading && !force) return loading;
  problem = "";
  loading = fetch("/api/models", { signal: AbortSignal.timeout(25000) })
    .then(async (res) => {
      if (!res.ok) throw new Error((await res.text().catch(() => "")) || `The model list failed (HTTP ${res.status}).`);
      const body = await res.json();
      info = { default: String(body.default || ""), models: Array.isArray(body.models) ? body.models.filter((m) => typeof m === "string") : [], router: readRouter(body.router) };
      if (body.error) problem = String(body.error);
      else if (settings.model && info.models.length && settings.model !== info.default && !info.models.includes(settings.model)) { settings.model = ""; persist(); }
      return info;
    })
    .catch((err) => { problem = err.name === "TimeoutError" ? "The model list took too long to load." : err.message; loading = null; return info; })
    .finally(() => { renderModelPicker(); });
  return loading;
}

function readRouter(router) {
  if (!router || typeof router.model !== "string" || !Array.isArray(router.routes)) return null;
  return { model: router.model, routes: router.routes.filter((r) => typeof r?.name === "string" && typeof r?.model === "string") };
}

// The router's pick for the open chat: `{model, route, error?}` from its latest reply that has one; `started` when the
// chat already has replies without one (it began before routing or with a picked model, and stays on MODEL_NAME).
function chatRoute() {
  const replies = (active()?.messages || []).filter((m) => m.role === "assistant");
  const routed = replies.findLast((m) => typeof m.routed?.model === "string")?.routed;
  return routed || (replies.length ? "started" : null);
}

// How the button and the menu's default row describe what answers when no model is picked.
function automatic() {
  const def = info?.default ? `the server default (${info.default})` : "the server default";
  const defLabel = info?.default ? shortName(info.default) : "";
  if (!info?.router) return { label: defLabel, detail: "default", title: def };
  const routed = chatRoute();
  if (routed === "started") return { label: defLabel, detail: "router picks for new chats", title: `${def}, because this chat started before auto routing picked one` };
  if (!routed) return { label: "Auto", detail: "router picks for this chat", title: `picked by the router (${info.router.model}) from your first message; a later message can move the chat up to a stronger or private model, never down` };
  if (!routed.route) return { label: shortName(routed.model), detail: `this chat: ${shortName(routed.model)}`, title: `${routed.model}, because the router failed${routed.error ? ` (${routed.error})` : ""}` };
  return { label: shortName(routed.model), detail: `this chat: ${shortName(routed.model)} (${routed.route})`, title: `${routed.model}, picked by the router as ${routed.route} for this chat${routed.route === "private" ? "" : "; a later message can still move it up"}` };
}

// The highest effort the router named or Jammy raised itself to in the open chat (both only go up), and who set it.
const EFFORT_ORDER = ["low", "medium", "high"];
function chatEffort() {
  let best = null;
  for (const m of (active()?.messages || []).filter((m) => m.role === "assistant")) {
    const found = [[m.routed?.effort, "the router"], ...(Array.isArray(m.raised) ? m.raised.map((r) => [r?.to, "Jammy"]) : [])];
    for (const [effort, by] of found) if (EFFORT_ORDER.includes(effort) && (!best || EFFORT_ORDER.indexOf(effort) >= EFFORT_ORDER.indexOf(best.effort))) best = { effort, by };
  }
  return best;
}

// What Auto effort means for the open chat: the router's pick or Jammy's own raise, else medium.
function autoEffort(routed) {
  const chat = chatEffort();
  if (chat) return `Auto (${chat.effort}, ${chat.by === "Jammy" ? "raised by Jammy" : "picked by the router"})`;
  return info?.router && !routed ? "Auto (the router picks)" : "Auto (medium)";
}

// For the /model and /effort commands. `pickModel` takes a full or short model name, or any part of one that only one
// model has; "auto" or "default" goes back to the server default (and the router, when it is on). It says what
// happened, or throws with why not.
export async function pickModel(query) {
  const q = query.trim().toLowerCase();
  if (!q || q === "auto" || q === "default") {
    settings.model = ""; persist(); renderModelPicker();
    return info?.router ? "Model: Auto. The router picks one for each new chat." : `Model: the server default${info?.default ? ` (${shortName(info.default)})` : ""}.`;
  }
  await loadModels();
  const models = [...new Set([info?.default, ...(info?.models || [])].filter(Boolean))];
  if (!models.length) throw new Error(problem || "The proxy lists no models, so replies use the server default.");
  const exact = models.filter((m) => m.toLowerCase() === q || shortName(m).toLowerCase() === q);
  const found = exact.length ? exact : models.filter((m) => m.toLowerCase().includes(q));
  if (!found.length) throw new Error(`No model matches “${query.trim()}”. Open the model menu to see them all.`);
  if (found.length > 1) throw new Error(`${found.length} models match “${query.trim()}”: ${found.slice(0, 5).map(shortName).join(", ")}${found.length > 5 ? "…" : ""}. Type more of the name.`);
  settings.model = found[0] === info?.default ? "" : found[0]; persist(); renderModelPicker();
  return `Model: ${shortName(found[0])}.`;
}
export function modelNames() { return [...new Set([info?.default, ...(info?.models || [])].filter(Boolean))]; }
export function pickEffort(value) {
  const e = value.trim().toLowerCase();
  if (e && e !== "auto" && !EFFORTS.includes(e)) throw new Error("Effort is auto, low, medium or high.");
  settings.effort = e === "auto" ? "" : e; persist(); renderModelPicker();
  return `Reasoning effort: ${e && e !== "auto" ? e : "Auto"}.`;
}

export function renderModelPicker() {
  const effort = chosenEffort(), routed = chatRoute();
  const model = settings.model || "";
  const auto = automatic();
  const parts = [model ? shortName(model) : auto.label, effort ? effort[0].toUpperCase() + effort.slice(1) : ""].filter(Boolean);
  label.textContent = parts.join(" · ");
  button.classList.toggle("named", parts.length > 0);
  const safety = { auto: "Auto", approval: "Approval", off: "Off" }[state.safety?.mode];
  const title = `Model: ${model || auto.title}. Reasoning effort: ${effort || autoEffort(routed)}.` + (safety ? ` Shell safety: ${safety}.` : "");
  button.title = title;
  button.setAttribute("aria-label", (safety ? "Choose model, reasoning effort and shell safety. " : "Choose model and reasoning effort. ") + title);
  efforts.querySelectorAll(".effort").forEach((b) => b.setAttribute("aria-checked", String(b.dataset.e === effort)));
  if (!menu.hidden) renderList();
}

// Favourites: the models starred in the menu, kept on the server so every device has the same short list. With some
// starred, the menu shows only those (and the default) until "All models" or a search; with none, it shows them all.
let favourites = [], unstarred = new Set(), showAll = false;
const favs = () => new Set(favourites);

function loadFavourites() {
  if (!backend) return;
  fetch("/api/models/favourites", { signal: AbortSignal.timeout(15000) })
    .then((res) => (res.ok ? res.json() : null))
    .then((body) => { if (Array.isArray(body?.favourites)) { favourites = body.favourites.filter((m) => typeof m === "string"); if (!menu.hidden) renderList(); } })
    .catch(() => {});
}

async function toggleFavourite(name) {
  const before = favourites;
  const starred = before.includes(name);
  if (list.classList.contains("all")) showAll = true; // starring from the full list keeps it open
  favourites = starred ? before.filter((m) => m !== name) : [...before, name];
  if (starred && !showAll) unstarred.add(name); else unstarred.delete(name);
  renderList(name);
  try {
    const res = await fetch("/api/models/favourites", { method: "PUT", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ favourites }), signal: AbortSignal.timeout(15000) });
    if (!res.ok) throw new Error((await res.json().catch(() => null))?.error || `Jammy couldn't save your favourites (HTTP ${res.status}).`);
  } catch (err) {
    favourites = before; unstarred.delete(name);
    renderList(name);
    note.textContent = err.name === "TimeoutError" ? "Saving your favourites took too long." : err.message;
    note.classList.add("err");
  }
}

// "opencode-go/kimi-k2" is model "kimi-k2" from provider "opencode-go". A name with no slash has no provider.
const providerOf = (name) => (name.includes("/") ? name.slice(0, name.indexOf("/")) : "");
const withinProvider = (name) => name.slice(providerOf(name).length ? providerOf(name).length + 1 : 0);
const byName = (a, b) => a.localeCompare(b, undefined, { numeric: true, sensitivity: "base" });

function option(name, value, detail, { short = false, star = true } = {}) {
  const row = document.createElement("div");
  row.className = "model-row";
  const b = document.createElement("button");
  b.type = "button"; b.className = "model-opt"; b.setAttribute("role", "radio");
  b.dataset.model = value;
  b.setAttribute("aria-checked", String((settings.model || "") === value));
  b.title = name;
  if (short && name !== withinProvider(name)) b.setAttribute("aria-label", name);
  const n = document.createElement("span"); n.className = "n"; n.textContent = short ? withinProvider(name) : name; b.appendChild(n);
  if (detail) { const d = document.createElement("span"); d.className = "d"; d.textContent = detail; b.appendChild(d); }
  row.appendChild(b);
  if (star && value) {
    const on = favs().has(value);
    const s = document.createElement("button");
    s.type = "button"; s.className = "model-star"; s.tabIndex = -1; s.dataset.star = value;
    s.setAttribute("aria-pressed", String(on));
    s.setAttribute("aria-label", `Favourite ${value}`);
    s.title = on ? "Remove from favourites" : "Add to favourites";
    s.textContent = on ? "★" : "☆";
    row.appendChild(s);
  }
  return row;
}

function heading(text) {
  const h = document.createElement("div");
  h.className = "model-group"; h.setAttribute("aria-hidden", "true"); h.textContent = text;
  return h;
}

// Every model, grouped by provider (a heading per provider, providers A to Z, then names with no provider).
function grouped(names) {
  const groups = new Map();
  for (const m of names) { const p = providerOf(m); if (!groups.has(p)) groups.set(p, []); groups.get(p).push(m); }
  const order = [...groups.keys()].sort((a, b) => (!a) - (!b) || byName(a, b));
  const labelled = order.length > 1 || order[0] !== "";
  const out = [];
  for (const p of order) {
    if (labelled) out.push(heading(p || "Other"));
    for (const m of groups.get(p).sort((a, b) => byName(withinProvider(a), withinProvider(b)))) out.push(option(m, m, "", { short: labelled && !!p }));
  }
  return out;
}

function renderList(focusStar) {
  const models = info?.models || [];
  const def = info?.default || "";
  const auto = automatic(), defName = info?.router ? "Auto" : def || "Server default";
  filter.hidden = models.length < FILTER_FROM;
  filter.placeholder = `Search ${models.length} models`;
  const words = filter.hidden ? [] : filter.value.trim().toLowerCase().split(/\s+/).filter(Boolean);
  const matches = (m) => words.every((w) => m.toLowerCase().includes(w));
  const starred = favs();
  const others = models.filter((m) => m !== def);
  const short = !words.length && !showAll && (starred.size > 0 || unstarred.size > 0) && models.length >= FILTER_FROM;
  const rows = [];
  if (words.length) {
    if (def && matches(def)) rows.push(option(defName, "", auto.detail, { star: false }));
    rows.push(...grouped(others.filter(matches)));
  } else {
    rows.push(option(defName, "", auto.detail, { star: false }));
    if (short) {
      const picked = settings.model && settings.model !== def && !starred.has(settings.model) && !unstarred.has(settings.model) ? [settings.model] : [];
      const shown = [...picked, ...others.filter((m) => starred.has(m) || unstarred.has(m)).sort((a, b) => byName(withinProvider(a), withinProvider(b)))];
      for (const m of shown) rows.push(option(m, m, providerOf(m), { short: true }));
      for (const m of favourites) if (!models.includes(m) && m !== def) rows.push(option(m, m, "not listed now"));
    } else rows.push(...grouped(others));
  }
  list.replaceChildren(...rows);
  list.classList.toggle("all", !short);
  more.hidden = words.length > 0 || models.length < FILTER_FROM || (!starred.size && !unstarred.size);
  more.textContent = short ? `All ${models.length} models` : "Favourites only";
  more.setAttribute("aria-expanded", String(!short));
  if (focusStar) list.querySelector(`.model-star[data-star="${CSS.escape(focusStar)}"]`)?.focus();
  note.classList.toggle("err", !!problem);
  if (loading && !info) note.textContent = "Loading models from the proxy…";
  else if (problem) note.textContent = problem;
  else if (!models.length) note.textContent = "The proxy listed no models, so replies use the server default.";
  else if (words.length && !list.querySelector(".model-opt")) note.textContent = "No model matches.";
  else if (!starred.size && !unstarred.size && models.length >= FILTER_FROM) note.textContent = "Star ☆ the models you use and the menu will show just those.";
  else note.textContent = "";
}

function openMenu() {
  menu.hidden = false; button.setAttribute("aria-expanded", "true");
  filter.value = ""; showAll = false; unstarred = new Set();
  renderList();
  if (!info || problem) loadModels(true);
  loadFavourites();
  (filter.hidden ? list.querySelector('[aria-checked="true"]') || list.firstElementChild : filter)?.focus();
}
export function closeModelMenu(focus = true) {
  if (menu.hidden) return false;
  menu.hidden = true; button.setAttribute("aria-expanded", "false");
  if (focus) button.focus();
  return true;
}

button.addEventListener("click", () => (menu.hidden ? openMenu() : closeModelMenu()));
list.addEventListener("click", (e) => {
  const star = e.target.closest(".model-star");
  if (star) { toggleFavourite(star.dataset.star); return; }
  const b = e.target.closest(".model-opt"); if (!b) return;
  settings.model = b.dataset.model; persist(); renderModelPicker(); closeModelMenu(false); input.focus();
});
efforts.addEventListener("click", (e) => {
  const b = e.target.closest(".effort"); if (!b) return;
  settings.effort = b.dataset.e; persist(); renderModelPicker();
});
filter.addEventListener("input", () => renderList());
document.addEventListener("jammy:safety", () => renderModelPicker());
more.addEventListener("click", () => { showAll = !showAll; unstarred = new Set(); renderList(); (list.querySelector('[aria-checked="true"]') || list.querySelector(".model-opt"))?.focus(); });
filter.addEventListener("keydown", (e) => {
  if (e.key === "Enter") { e.preventDefault(); list.querySelector(".model-opt")?.click(); }
  if (e.key === "ArrowDown") { e.preventDefault(); list.querySelector(".model-opt")?.focus(); }
});
// Arrow keys move through the models and the efforts, like the radio groups they are. In the models, Right moves to a
// model's star and Left back to the model.
list.addEventListener("keydown", (e) => {
  const star = e.target.closest(".model-star");
  if (e.key === "ArrowRight" && !star) { const s = e.target.closest(".model-row")?.querySelector(".model-star"); if (s) { e.preventDefault(); s.focus(); } return; }
  if (e.key === "ArrowLeft" && star) { e.preventDefault(); star.previousElementSibling.focus(); return; }
  const step = { ArrowDown: 1, ArrowUp: -1 }[e.key]; if (!step) return;
  const items = [...list.querySelectorAll(".model-opt")], at = items.indexOf(e.target.closest(".model-row")?.querySelector(".model-opt"));
  if (at < 0) return;
  e.preventDefault();
  if (at === 0 && step < 0 && !filter.hidden) { filter.focus(); return; }
  const next = items[(at + step + items.length) % items.length];
  (star ? next.parentElement.querySelector(".model-star") || next : next).focus();
});
efforts.addEventListener("keydown", (e) => {
  const step = { ArrowDown: 1, ArrowRight: 1, ArrowUp: -1, ArrowLeft: -1 }[e.key]; if (!step) return;
  const items = [...efforts.querySelectorAll(".effort")], at = items.indexOf(document.activeElement);
  if (at < 0) return;
  e.preventDefault();
  items[(at + step + items.length) % items.length].focus();
});
menu.addEventListener("keydown", (e) => { if (e.key === "Escape") { e.stopPropagation(); closeModelMenu(); } });
document.addEventListener("pointerdown", (e) => { if (!menu.hidden && !menu.contains(e.target) && !button.contains(e.target)) closeModelMenu(false); });
document.addEventListener("focusin", (e) => { if (!menu.hidden && !menu.contains(e.target) && e.target !== button) closeModelMenu(false); });
