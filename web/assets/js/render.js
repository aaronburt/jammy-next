import { autosize, updateSend } from "./composer.js";
import { backend } from "./config.js";
import { renderEmpty } from "./greetings.js";
import { renderHistory } from "./history.js";
import { fillBot, msgEl } from "./messages.js";
import { setPresence } from "./presence.js";
import { renderModelPicker } from "./models.js";
import { renderQueue } from "./reply.js";
import { column, scrollDown, scroller } from "./scroll.js";
import { app } from "./settings.js";
import { active, activeReply, settings, ui } from "./state.js";
import { $ } from "./util.js";
import { state } from "./state.js";

export function renderChat() {
  const c = active();
  const top = state.restoredTop ?? scroller.scrollTop;
  const focusedHit = document.activeElement?.classList.contains("search-hit");
  state.restoredTop = undefined;
  $("chatTitle").textContent = c?.messages.length ? c.title : "New chat";
  $("handoffBtn").hidden = !c?.messages.length;
  column.classList.toggle("is-empty", !c || !c.messages.length);
  if (!c || !c.messages.length) renderEmpty();
  else {
    column.innerHTML = "";
    c.messages.forEach((m, i) => {
      const element = msgEl(m, i, c);
      column.appendChild(element);
      if (m.id === state.searchHit) {
        element.classList.add("search-hit"); element.tabIndex = -1;
        if (focusedHit) element.focus({ preventScroll: true });
      }
    });
    renderQueue();
  }
  if (!state.stick) scroller.scrollTop = top;
  scrollDown();
  renderModelPicker();
}
// The privacy shield's list changed: redraw so the details it hides are highlighted (shield.js).
document.addEventListener("jammy:shield", () => { if (state.view === "chat") renderChat(); });
export function updateLive(m) { const d = column.querySelector(`.msg[data-id="${m.id}"]`); if (d) fillBot(d, m, true); scrollDown(); }

export function renderChrome() {
  const root = document.documentElement;
  root.dataset.flavour = settings.flavour;
  document.querySelectorAll(".flav").forEach((b) => b.setAttribute("aria-pressed", String(b.dataset.f === settings.flavour)));
  renderModelPicker();
  if (state.theme === "system") root.removeAttribute("data-theme"); else root.dataset.theme = state.theme;
  $("themeTip").textContent = "Theme: " + state.theme;
  app.classList.toggle("hist-open", ui.hist);
  $("histBtn").setAttribute("aria-pressed", String(ui.hist));
  $("backendNotice").hidden = backend;
  const wasPanel = app.classList.contains("view-panel");
  app.classList.toggle("view-panel", state.view !== "chat");
  app.classList.toggle("view-jobs", state.view === "jobs");
  app.classList.toggle("view-mcp", state.view === "mcp");
  app.classList.toggle("view-files", state.view === "files");
  app.classList.toggle("view-memory", state.view === "memory");
  if (wasPanel && state.view === "chat") autosize();
  $("jobsTab").setAttribute("aria-pressed", String(state.view === "jobs"));
  $("mcpTab").setAttribute("aria-pressed", String(state.view === "mcp"));
  $("filesTab").setAttribute("aria-pressed", String(state.view === "files"));
  $("memoryTab").setAttribute("aria-pressed", String(state.view === "memory"));
}
export function renderAll() { renderChrome(); renderHistory(); renderChat(); updateSend(); if (!activeReply()) setPresence(""); }
