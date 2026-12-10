import { deleteConv, newConv, titleFrom } from "./chats.js";
import { drafts, loadDraft, moveDraft } from "./drafts.js";
import { renderAll } from "./render.js";
import { run } from "./reply.js";
import { column, scrollPositions, scroller, updateJump } from "./scroll.js";
import { closeNav } from "./settings.js";
import { active, activeReply, replies, save } from "./state.js";
import { $, isPhone } from "./util.js";
import { state } from "./state.js";

export const historyPattern = (term) => term ? new RegExp(term.replace(/[.*+?^$(){}|[\]\\]/g, "\\$&"), "iu") : null;
const SOURCES = { scheduled: "Scheduled", discord: "Discord" };
export function histRows(pattern) {
  const rows = [];
  state.convs.forEach((c) => {
    if (pattern && !pattern.test(c.title) && !c.messages.some((m) => pattern.test(m.content || ""))) return;
    rows.push({ local: c, id: c.id, title: c.title || "New chat", at: c.updated });
  });
  return rows.sort((a, b) => b.at - a.at);
}
function toggleChatPin(row) {
  if (row.local.pinned) delete row.local.pinned;
  else row.local.pinned = true;
  save(); renderHistory();
  $("convs").querySelector(`.history-pin[data-chat="${CSS.escape(row.id)}"]`)?.focus({ preventScroll: true });
}
function replyActivity(c) {
  const reply = replies.get(c.id);
  if (reply?.approvals.size) return "Needs approval";
  if (reply) return "Running";
  if (c.unreadReply) return c.messages.at(-1)?.error ? "Reply failed" : "New reply";
  return "";
}
function appendSearchMatches(nav, c, pattern) {
  for (const m of c.messages.slice().reverse()) {
    const content = m.content || "";
    const match = pattern.exec(content);
    if (!match) continue;
    const start = Math.max(0, match.index - 35), end = match.index + match[0].length;
    const b = document.createElement("button"); b.type = "button"; b.className = "conv-match";
    const mark = document.createElement("mark"); mark.textContent = match[0];
    b.append((m.role === "user" ? "You: " : "Jammy: ") + (start ? "…" : "") + content.slice(start, match.index), mark, content.slice(end, end + 65) + (end + 65 < content.length ? "…" : ""));
    b.onclick = () => open(c.id, m.id);
    nav.appendChild(b);
  }
}
export function renderHistory() {
  const nav = $("convs"); nav.innerHTML = "";
  const pattern = historyPattern(state.query.trim());
  const rows = histRows(pattern).sort((a, b) => Number(!!b.local.pinned) - Number(!!a.local.pinned));
  $("histCount").textContent = rows.length ? rows.length + (rows.length > 1 ? " chats" : " chat") : "";
  if (!rows.length) nav.innerHTML = `<div class="eyebrow">${pattern ? "No matches" : "No chats yet"}</div>`;
  const day = (t) => { const d = new Date(t); d.setHours(0, 0, 0, 0); return d.getTime(); };
  const today = day(Date.now()); let lastLabel = "";
  rows.forEach((r) => {
    const pinned = !!r.local.pinned;
    const d = r.at ? day(r.at) : 0; const label = pinned ? "Pinned" : d === today ? "Today" : d === today - 864e5 ? "Yesterday" : "Earlier";
    if (label !== lastLabel) { const l = document.createElement("div"); l.className = "eyebrow"; l.textContent = label; nav.appendChild(l); lastLabel = label; }
    const b = document.createElement("button"); b.type = "button"; b.className = "conv" + (r.id === state.activeId ? " active" : "");
    if (r.id === state.activeId) b.setAttribute("aria-current", "true");
    b.innerHTML = `<span class="conv-label"><span class="t"></span></span><span class="del" role="button" aria-label="Delete chat"><svg width="15" height="15"><use href="#i-trash"/></svg></span>`;
    b.querySelector(".t").textContent = r.title; b.title = r.title;
    const activity = replyActivity(r.local);
    if (activity) {
      const badge = document.createElement("span");
      badge.className = activity === "Running" ? "activity" : "activity attention";
      badge.textContent = activity;
      b.querySelector(".conv-label").appendChild(badge);
    }
    if (SOURCES[r.local.source]) {
      const source = document.createElement("span");
      source.className = "source"; source.textContent = SOURCES[r.local.source];
      b.querySelector(".conv-label").appendChild(source);
    }
    b.onclick = (e) => {
      if (e.target.closest(".del")) {
        deleteConv(r.local.id);
        return;
      }
      open(r.local.id);
    };
    const entry = document.createElement("div"); entry.className = "history-entry";
    const pin = document.createElement("button");
    pin.type = "button"; pin.className = "icon-btn history-pin"; pin.dataset.chat = r.id;
    pin.setAttribute("aria-label", "Pin " + r.title); pin.setAttribute("aria-pressed", String(pinned));
    pin.title = pinned ? "Unpin chat" : "Pin chat";
    pin.innerHTML = '<svg width="16" height="16" aria-hidden="true"><use href="#i-pin"/></svg>';
    pin.onclick = () => toggleChatPin(r);
    entry.append(b, pin); nav.appendChild(entry);
    if (pattern) appendSearchMatches(nav, r.local, pattern);
  });
}
export function selectChat(id, replace = false) {
  const keepDraft = state.view !== "chat" && state.activeId === id;
  state.view = "chat";
  const pending = id === null && !keepDraft && drafts.get(null);
  if (pending && (pending.text || pending.refs.length)) {
    const c = newConv();
    c.title = titleFrom(pending.text);
    moveDraft(null, c.id);
    save();
  }
  const hash = id ? "#chat=" + encodeURIComponent(id) : "";
  if (location.hash !== hash) {
    const url = new URL(location.href);
    url.hash = hash;
    if (replace) history.replaceState(history.state, "", url);
    else history.pushState(history.state, "", url);
  }
  if (id !== state.activeId) {
    scrollPositions.set(state.activeId, { top: scroller.scrollTop, stick: state.stick });
    state.activeId = id;
    const position = scrollPositions.get(id);
    state.stick = position?.stick ?? true; state.restoredTop = position?.top ?? 0;
  }
  state.searchHit = "";
  loadDraft();
}
export function markReplyRead(c) {
  if (!c?.unreadReply || document.hidden) return false;
  delete c.unreadReply;
  return true;
}
export function open(id, messageId, replace = false) {
  selectChat(id, replace);
  if (markReplyRead(active()) || (id && !replace)) save();
  renderAll(); if (isPhone()) closeNav();
  if (messageId) {
    const target = column.querySelector(`.msg[data-id="${CSS.escape(messageId)}"]`);
    if (target) {
      state.stick = false; state.searchHit = messageId;
      target.classList.add("search-hit");
      target.tabIndex = -1; target.focus({ preventScroll: true });
      scroller.scrollTop += target.getBoundingClientRect().top - scroller.getBoundingClientRect().top - 16;
      updateJump();
    }
  }
  const c = active(), last = c?.messages.at(-1);
  if (last?.reply && !activeReply()) run(c, last);
}
