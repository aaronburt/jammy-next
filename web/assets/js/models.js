// The model picker and reasoning effort. Both live at the end of the Quick / Balanced / Smart pill: 🎛️ opens a menu
// with the models the LiteLLM proxy lists (GET /api/models) and the effort. Auto effort follows the level (Quick low,
// Balanced medium, Smart high). The choices are kept per device in `settings.model` and `settings.effort`, and the
// server sends them with each reply. Settings → Model edits the same model name and can test it.
import { complete } from "./backend.js";
import { backend } from "./config.js";
import { input } from "./dom.js";
import { persist, settings } from "./state.js";
import { $ } from "./util.js";

export const EFFORTS = ["low", "medium", "high"];
const AUTO_EFFORT = { quick: "low", deep: "medium", critical: "high" };
const LEVEL_NAMES = { quick: "Quick", deep: "Balanced", critical: "Smart" };
const FILTER_FROM = 8;

const button = $("modelBtn"), label = $("modelLabel"), menu = $("modelMenu"), list = $("modelList"), filter = $("modelFilter");
const note = $("modelNote"), efforts = $("efforts"), effortNote = $("effortNote");
let info = null, loading = null, problem = "";

const shortName = (name) => name.split("/").pop();
const chosenEffort = () => (EFFORTS.includes(settings.effort) ? settings.effort : "");

// The models from the proxy, fetched once a page load (and again after a failure). The page can still send any
// name typed in Settings, so a failure only leaves the list empty.
export function loadModels(force = false) {
  if (!backend) return Promise.resolve(null);
  if (loading && !force) return loading;
  problem = "";
  loading = fetch("/api/models", { signal: AbortSignal.timeout(25000) })
    .then(async (res) => {
      if (!res.ok) throw new Error((await res.text().catch(() => "")) || `The model list failed (HTTP ${res.status}).`);
      const body = await res.json();
      info = { default: String(body.default || ""), models: Array.isArray(body.models) ? body.models.filter((m) => typeof m === "string") : [] };
      if (body.error) problem = String(body.error);
      return info;
    })
    .catch((err) => { problem = err.name === "TimeoutError" ? "The model list took too long to load." : err.message; loading = null; return info; })
    .finally(() => { renderModelPicker(); fillDatalist(); });
  return loading;
}

export function renderModelPicker() {
  const effort = chosenEffort(), level = LEVEL_NAMES[settings.mood] ? settings.mood : "quick";
  const model = settings.model || "";
  const parts = [model ? shortName(model) : "", effort ? effort[0].toUpperCase() + effort.slice(1) : ""].filter(Boolean);
  label.textContent = parts.join(" · ");
  button.classList.toggle("custom", parts.length > 0);
  const def = info?.default ? `the server default (${info.default})` : "the server default";
  const title = `Model: ${model || def}. Reasoning effort: ${effort || `Auto (${AUTO_EFFORT[level]} for ${LEVEL_NAMES[level]})`}.`;
  button.title = title;
  button.setAttribute("aria-label", "Choose model and reasoning effort. " + title);
  efforts.querySelectorAll(".effort").forEach((b) => b.setAttribute("aria-checked", String(b.dataset.e === effort)));
  effortNote.textContent = effort
    ? `Every level uses ${effort}. Models that can't reason ignore it.`
    : `Follows the level: Quick is low, Balanced medium, Smart high. Now ${AUTO_EFFORT[level]}.`;
  if (!menu.hidden) renderList();
}

function option(name, value, detail) {
  const b = document.createElement("button");
  b.type = "button"; b.className = "model-opt"; b.setAttribute("role", "radio");
  b.dataset.model = value;
  b.setAttribute("aria-checked", String((settings.model || "") === value));
  const n = document.createElement("span"); n.className = "n"; n.textContent = name; b.appendChild(n);
  if (detail) { const d = document.createElement("span"); d.className = "d"; d.textContent = detail; b.appendChild(d); }
  return b;
}

function renderList() {
  const models = info?.models || [];
  filter.hidden = models.length < FILTER_FROM;
  const q = filter.hidden ? "" : filter.value.trim().toLowerCase();
  list.replaceChildren();
  if (!q) list.appendChild(option(info?.default || "Server default", "", "default"));
  const custom = settings.model && !models.includes(settings.model) && settings.model !== info?.default;
  if (custom && (!q || settings.model.toLowerCase().includes(q))) list.appendChild(option(settings.model, settings.model, "typed in Settings"));
  for (const m of models) if (m !== info?.default && (!q || m.toLowerCase().includes(q))) list.appendChild(option(m, m));
  if (loading && !info) note.textContent = "Loading models from the proxy…";
  else if (problem) note.textContent = problem;
  else if (!models.length) note.textContent = "The proxy listed no models. Type a name in Settings to use another one.";
  else if (q && list.children.length === 0) note.textContent = "No model matches.";
  else note.textContent = "";
  note.classList.toggle("err", !!problem);
}

function openMenu() {
  menu.hidden = false; button.setAttribute("aria-expanded", "true");
  filter.value = "";
  renderList();
  if (!info || problem) loadModels(true);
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
  const b = e.target.closest(".model-opt"); if (!b) return;
  settings.model = b.dataset.model; persist(); renderModelPicker(); closeModelMenu(false); input.focus();
});
efforts.addEventListener("click", (e) => {
  const b = e.target.closest(".effort"); if (!b) return;
  settings.effort = b.dataset.e; persist(); renderModelPicker();
});
filter.addEventListener("input", renderList);
filter.addEventListener("keydown", (e) => {
  if (e.key === "Enter") { e.preventDefault(); list.querySelector(".model-opt")?.click(); }
  if (e.key === "ArrowDown") { e.preventDefault(); list.querySelector(".model-opt")?.focus(); }
});
// Arrow keys move through the models and the efforts, like the radio groups they are.
for (const [group, selector] of [[list, ".model-opt"], [efforts, ".effort"]]) {
  group.addEventListener("keydown", (e) => {
    const step = { ArrowDown: 1, ArrowRight: 1, ArrowUp: -1, ArrowLeft: -1 }[e.key]; if (!step) return;
    const items = [...group.querySelectorAll(selector)], at = items.indexOf(document.activeElement);
    if (at < 0) return;
    e.preventDefault();
    if (group === list && at === 0 && step < 0 && !filter.hidden) { filter.focus(); return; }
    items[(at + step + items.length) % items.length].focus();
  });
}
menu.addEventListener("keydown", (e) => { if (e.key === "Escape") { e.stopPropagation(); closeModelMenu(); } });
document.addEventListener("pointerdown", (e) => { if (!menu.hidden && !menu.contains(e.target) && !button.contains(e.target)) closeModelMenu(false); });
document.addEventListener("focusin", (e) => { if (!menu.hidden && !menu.contains(e.target) && e.target !== button) closeModelMenu(false); });

// Settings → Model: suggestions from the proxy, and a one-word request to check the chosen model answers.
function fillDatalist() {
  const options = [...new Set([info?.default, ...(info?.models || [])].filter(Boolean))].map((m) => { const o = document.createElement("option"); o.value = m; return o; });
  $("sModelList").replaceChildren(...options);
}
const help = $("sModelHelp"), test = $("sModelTest");
const HELP = help.textContent;
test.addEventListener("click", async () => {
  const model = $("sModel").value.trim();
  const name = model || info?.default || "the default model";
  test.disabled = true; help.classList.remove("err"); help.textContent = `Asking ${name}…`;
  try {
    const text = await complete([{ role: "user", content: "Reply with the single word OK." }], { model, signal: AbortSignal.timeout(60000) });
    help.textContent = `OK, ${name} answered${text.trim() ? `: “${text.trim().slice(0, 80)}”` : "."}`;
  } catch (err) {
    help.textContent = err.name === "TimeoutError" ? `${name} didn't answer within a minute.` : err.message;
    help.classList.add("err");
  } finally { test.disabled = false; }
});
export function resetModelHelp() { help.textContent = HELP; help.classList.remove("err"); }
