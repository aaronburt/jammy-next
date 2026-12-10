import { stop } from "./composer.js";
import { version } from "./config.js";
import { input } from "./dom.js";
import { markReplyRead, open, renderHistory } from "./history.js";
import { outputDialog } from "./outputs.js";
import { defaultPersona, savePersona } from "./persona.js";
import { renderAll, renderChrome } from "./render.js";
import { closeModelMenu, loadModels, resetModelHelp } from "./models.js";
import { loadSafety } from "./safety.js";
import { active, activeReply, persist, save, settings, ui } from "./state.js";
import { store } from "./storage.js";
import { $, isPhone } from "./util.js";
import { state } from "./state.js";

$("buildVersion").textContent = version ? `Version ${version}` : "";
export const drawer = $("drawer"), scrim = $("scrim"), app = $("app");
function openSettings() {
  $("sModel").value = settings.model; $("sName").value = settings.name;
  $("sPersona").checked = settings.persona; $("sGreet").checked = settings.aiGreet; $("sFollow").checked = settings.aiFollow; $("sThink").value = settings.thinkView || "auto"; $("sPrompt").value = settings.prompt;
  drawer.hidden = false; scrim.hidden = false; closeNav(true);
  loadSafety(); resetModelHelp(); loadModels();
}
function closeSettings() { drawer.hidden = true; syncScrim(); }
const readForm = () => ({ model: $("sModel").value.trim(), name: $("sName").value.trim(), persona: $("sPersona").checked, aiGreet: $("sGreet").checked, aiFollow: $("sFollow").checked, thinkView: $("sThink").value, prompt: $("sPrompt").value || defaultPersona() });
$("openSettings").onclick = openSettings;
$("closeSettings").onclick = closeSettings; $("cancelSettings").onclick = closeSettings;
$("saveSettings").onclick = () => {
  Object.assign(settings, readForm()); persist(); closeSettings(); renderAll();
  savePersona(settings);
};
function syncScrim() { scrim.hidden = drawer.hidden && !app.classList.contains("nav-open"); }
export function closeNav(keepScrim) { app.classList.remove("nav-open"); if (!keepScrim) syncScrim(); }
$("histBtn").onclick = () => {
  if (isPhone()) { app.classList.toggle("nav-open"); syncScrim(); renderChrome(); return; }
  ui.hist = !ui.hist; store.set("ui", ui); renderChrome(); if (ui.hist) setTimeout(() => $("search").focus(), 220);
};
document.addEventListener("visibilitychange", () => {
  if (document.hidden) return;
  if (markReplyRead(active())) { save(); renderHistory(); }
});
scrim.onclick = () => { closeSettings(); closeNav(); syncScrim(); };
$("homeBtn").onclick = () => { open(null); closeNav(); input.focus(); };
$("search").addEventListener("input", (e) => { state.query = e.target.value; renderHistory(); });
$("moods").addEventListener("click", (e) => { const b = e.target.closest(".mood"); if (!b) return; settings.mood = b.dataset.m; persist(); renderChrome(); input.focus(); });
$("themeBtn").onclick = () => { state.theme = { system: "light", light: "dark", dark: "system" }[state.theme]; store.set("theme", state.theme); renderChrome(); };
addEventListener("resize", () => { renderChrome(); syncScrim(); });
document.addEventListener("keydown", (e) => {
  if (e.key !== "Escape") return;
  if (closeModelMenu()) return;
  if ($("workDialog").open || $("handoffDialog").open || outputDialog.open) return;
  if (!drawer.hidden || app.classList.contains("nav-open")) { closeSettings(); closeNav(); syncScrim(); }
  else stop(activeReply());
});
