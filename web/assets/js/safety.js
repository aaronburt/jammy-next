// The shell command check: Auto rates each command and asks before risky ones, Off runs them as before. The choice is
// kept by the server, so it applies on every device and to scheduled jobs; `SHELL_RISK` in .env is only the default.
import { backend } from "./config.js";
import { state } from "./state.js";
import { $ } from "./util.js";

const chip = $("safetyChip"), field = $("safetyField"), select = $("sShellRisk"), help = $("safetyHelp");
let busy = false, problem = "";

function describe(info) {
  const auto = info.mode === "auto";
  const lines = [auto
    ? `Each command is rated before it runs: obvious ones by rules, the rest by ${info.model || "the classifier model"}. Commands rated ${info.ask_at === "medium" ? "medium or high" : "high"} wait for your approval.`
    : "Commands run without a check. The workspace container is still the safety boundary."];
  lines.push("Changes apply at once, without Save.");
  lines.push(info.setting ? "Chosen here, so it applies on every device and to scheduled jobs." : "Following SHELL_RISK in .env until you choose.");
  if (!info.can_save) lines.push("Set JAMMY_DATA_DIR to change this from the page.");
  return lines.join(" ");
}

export function renderSafety() {
  const info = state.safety;
  chip.hidden = field.hidden = !info;
  if (!info) return;
  const auto = info.mode === "auto";
  chip.textContent = auto ? "🛡 Auto" : "🛡 Off";
  chip.className = "safety-chip" + (auto ? " on" : "");
  chip.disabled = busy || !info.can_save;
  chip.title = `Shell command check: ${auto ? "Auto" : "Off"}. ${describe(info)}${info.can_save ? ` Press to turn it ${auto ? "off" : "on"}.` : ""}`;
  chip.setAttribute("aria-label", chip.title);
  select.value = info.mode;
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

async function choose(mode) {
  if (busy || !state.safety) return;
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
}

chip.onclick = () => choose(state.safety?.mode === "auto" ? "off" : "auto");
select.onchange = () => choose(select.value);
// Another device may have changed it.
document.addEventListener("visibilitychange", () => { if (!document.hidden) loadSafety(); });
loadSafety();
