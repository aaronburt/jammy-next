// The shell command check. Auto rates each command and allows or blocks it by itself, telling the agent a safer way when
// it blocks one; Approval holds risky ones for your answer; Off runs them as before. The choice is kept by the server, so
// it applies on every device and to scheduled jobs; `SHELL_RISK` in .env is only the default.
import { backend } from "./config.js";
import { state } from "./state.js";
import { $ } from "./util.js";

const chip = $("safetyChip"), field = $("safetyField"), select = $("sShellRisk"), help = $("safetyHelp");
const menu = $("safetyMenu"), opts = $("safetyOpts"), note = $("safetyNote");
const NAMES = { auto: "Auto", approval: "Approval", off: "Off" };
let busy = false, problem = "";

function describe(info) {
  const rated = `obvious ones by rules, the rest by ${info.model || "the classifier model"}, judged against what you asked for`;
  const at = info.ask_at === "medium" ? "medium or high" : "high";
  const lines = [{
    auto: `Each command is rated before it runs (${rated}). Commands rated ${at} are blocked without asking, and Jammy is told why and a safer way to do it.`,
    approval: `Each command is rated before it runs (${rated}). Commands rated ${at} wait for your approval.`,
  }[info.mode] || "Commands run without a check. The workspace container is still the safety boundary."];
  lines.push("Changes apply at once, without Save.");
  lines.push(info.setting ? "Chosen here, so it applies on every device and to scheduled jobs." : "Following SHELL_RISK in .env until you choose.");
  if (!info.can_save) lines.push("Set JAMMY_DATA_DIR to change this from the page.");
  return lines.join(" ");
}

export function renderSafety() {
  const info = state.safety;
  chip.hidden = field.hidden = !info;
  if (!info) { closeMenu(false); return; }
  const mode = NAMES[info.mode] ? info.mode : "off";
  chip.textContent = NAMES[mode];
  chip.className = "safety-chip" + (mode === "off" ? "" : " on " + mode);
  chip.disabled = busy || !info.can_save;
  chip.title = `Shell safety: ${NAMES[mode]}. ${describe(info)}`;
  chip.setAttribute("aria-label", chip.title);
  for (const opt of opts.querySelectorAll(".safety-opt")) {
    opt.setAttribute("aria-checked", String(opt.dataset.mode === mode));
    opt.disabled = busy;
  }
  note.textContent = problem || (info.setting ? "" : "Following SHELL_RISK in .env until you choose.");
  note.classList.toggle("err", !!problem);
  select.value = mode;
  select.disabled = busy || !info.can_save;
  help.textContent = problem || describe(info);
  help.classList.toggle("err", !!problem);
}

export async function loadSafety() {
  if (!backend) return;
  try {
    const res = await fetch("/api/safety", { signal: AbortSignal.timeout(12000) });
    if (!res.ok) throw new Error("HTTP " + res.status);
    state.safety = await res.json();
    problem = "";
  } catch {
    // Keep what is already shown; the check is still whatever the server has.
  }
  renderSafety();
}

export async function choose(mode) {
  if (busy || !state.safety) return busy ? "The shell safety mode is still changing." : "Shell safety isn’t available: Jammy has no backend.";
  busy = true; problem = ""; renderSafety();
  try {
    const res = await fetch("/api/safety", { method: "PUT", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ mode }), signal: AbortSignal.timeout(12000) });
    if (!res.ok) throw new Error((await res.text()).slice(0, 200) || "HTTP " + res.status);
    state.safety = await res.json();
  } catch (err) {
    problem = "Couldn’t change this: " + (err.message || err);
  } finally {
    busy = false; renderSafety();
  }
  return problem;
}

function openMenu() {
  menu.hidden = false; chip.setAttribute("aria-expanded", "true");
  (opts.querySelector('[aria-checked="true"]') || opts.querySelector(".safety-opt")).focus();
}
function closeMenu(focus = true) {
  if (menu.hidden) return;
  menu.hidden = true; chip.setAttribute("aria-expanded", "false");
  if (focus) chip.focus();
}

chip.onclick = () => (menu.hidden ? openMenu() : closeMenu());
opts.addEventListener("click", async (e) => {
  const opt = e.target.closest(".safety-opt"); if (!opt) return;
  await choose(opt.dataset.mode);
  if (!problem) closeMenu();
});
opts.addEventListener("keydown", (e) => {
  const step = { ArrowDown: 1, ArrowRight: 1, ArrowUp: -1, ArrowLeft: -1 }[e.key]; if (!step) return;
  const items = [...opts.querySelectorAll(".safety-opt")], at = items.indexOf(document.activeElement);
  if (at < 0) return;
  e.preventDefault();
  items[(at + step + items.length) % items.length].focus();
});
menu.addEventListener("keydown", (e) => { if (e.key === "Escape") { e.stopPropagation(); closeMenu(); } });
document.addEventListener("pointerdown", (e) => { if (!menu.hidden && !menu.contains(e.target) && !chip.contains(e.target)) closeMenu(false); });
document.addEventListener("focusin", (e) => { if (!menu.hidden && !menu.contains(e.target) && e.target !== chip) closeMenu(false); });
select.onchange = () => choose(select.value);
// Another device may have changed it.
document.addEventListener("visibilitychange", () => { if (!document.hidden) loadSafety(); });
loadSafety();
