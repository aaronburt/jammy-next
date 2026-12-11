// The shell command check. Auto rates each command and allows or blocks it by itself, telling the agent a safer way when
// it blocks one; Approval holds risky ones for your answer; Off runs them as before. The choice is kept by the server, so
// it applies on every device and to scheduled jobs; `SHELL_RISK` in .env is only the default. It is chosen in the model
// menu (a row under reasoning effort; the model button shows a small shield for it) or in Settings.
import { backend } from "./config.js";
import { state } from "./state.js";
import { $ } from "./util.js";

const field = $("safetyField"), select = $("sShellRisk"), help = $("safetyHelp");
const section = $("safetySection"), opts = $("safetyOpts"), note = $("safetyNote"), mark = $("safetyMark");
const NAMES = { auto: "Auto", approval: "Approval", off: "Off" };
const SHORT = {
  auto: "Risky commands are blocked without asking, and Jammy is told a safer way.",
  approval: "Risky commands wait for your Approve or Deny.",
  off: "No check. The workspace container is still the boundary.",
};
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
  section.hidden = field.hidden = mark.hidden = !info;
  if (info) {
    const mode = NAMES[info.mode] ? info.mode : "off";
    mark.className = "mood-shield " + mode;
    mark.title = `Shell safety: ${NAMES[mode]}`;
    mark.querySelector("use").setAttribute("href", mode === "off" ? "#i-shield-off" : "#i-shield");
    for (const opt of opts.querySelectorAll(".safety-opt")) {
      opt.setAttribute("aria-checked", String(opt.dataset.mode === mode));
      opt.disabled = !info.can_save; // not while saving: that would drop the keyboard focus
    }
    note.textContent = problem || [SHORT[mode], info.setting ? "" : "Following SHELL_RISK in .env until you choose.", info.can_save ? "" : "Set JAMMY_DATA_DIR to change this from the page."].filter(Boolean).join(" ");
    note.classList.toggle("err", !!problem);
    select.value = mode;
    select.disabled = busy || !info.can_save;
    help.textContent = problem || describe(info);
    help.classList.toggle("err", !!problem);
  }
  // The model button's label and tooltip name the mode too.
  document.dispatchEvent(new CustomEvent("jammy:safety"));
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

opts.addEventListener("click", (e) => {
  const opt = e.target.closest(".safety-opt"); if (opt) choose(opt.dataset.mode);
});
opts.addEventListener("keydown", (e) => {
  const step = { ArrowDown: 1, ArrowRight: 1, ArrowUp: -1, ArrowLeft: -1 }[e.key]; if (!step) return;
  const items = [...opts.querySelectorAll(".safety-opt")], at = items.indexOf(document.activeElement);
  if (at < 0) return;
  e.preventDefault();
  items[(at + step + items.length) % items.length].focus();
});
select.onchange = () => choose(select.value);
// Another device may have changed it.
document.addEventListener("visibilitychange", () => { if (!document.hidden) loadSafety(); });
loadSafety();
