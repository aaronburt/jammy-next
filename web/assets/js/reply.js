import { autosize, interrupt, updateSend } from "./composer.js";
import { STEP_MARK } from "./config.js";
import { input } from "./dom.js";
import { draft, loadDraft, messageText, refEmoji, refsBlocked, saveDrafts } from "./drafts.js";
import { abortFollow, startFollowups } from "./followups.js";
import { renderHistory } from "./history.js";
import { renderModelPicker } from "./models.js";
import { parseContent } from "./markdown.js";
import { takeRefs } from "./mentions.js";
import { setPresence } from "./presence.js";
import { renderChat, updateLive } from "./render.js";
import { column, scrollDown } from "./scroll.js";
import { activeReply, replies, save, settings } from "./state.js";
import { saveChatNow } from "./sync.js";
import { explainError, replayReply } from "./stream.js";
import { privateKey, uid } from "./util.js";
import { state } from "./state.js";

export function enqueue(text, refs) {
  const reply = activeReply();
  if (!reply) return;
  reply.pending.push({ text, refs });
  input.value = ""; draft().text = ""; saveDrafts(); autosize(); renderQueue(); updateSend(); scrollDown(true);
}
export function steerNow() {
  const reply = activeReply();
  if (!reply) return;
  const v = messageText(); if (v && !refsBlocked()) enqueue(v, takeRefs());
  if (!reply.pending.length) return;
  reply.steer = true; interrupt(reply);
}
export function renderQueue() {
  const old = column.querySelector(".queue"); if (old) old.remove();
  const reply = activeReply(), pending = reply?.pending;
  if (!pending?.length) return;
  const q = document.createElement("div"); q.className = "queue"; q.setAttribute("aria-label", "Messages waiting for this reply");
  pending.forEach((p) => {
    const b = document.createElement("div"); b.className = "qmsg";
    b.innerHTML = '<span></span><button type="button" aria-label="Remove this message" title="Remove"><svg width="14" height="14"><use href="#i-x"/></svg></button>';
    b.firstChild.textContent = p.text + (p.refs && p.refs.length ? "\n" + p.refs.map((r) => refEmoji(r) + " " + r.title).join("  ") : "");
    b.lastChild.onclick = () => { reply.pending = pending.filter((item) => item !== p); renderQueue(); updateSend(); scrollDown(); };
    q.appendChild(b);
  });
  const n = document.createElement("div"); n.className = "qnote"; n.innerHTML = "<span></span><button type=\"button\">Steer now</button>";
  n.firstChild.textContent = pending.length > 1 ? `${pending.length} messages wait for this reply` : "Waits for this reply to finish";
  n.lastChild.title = "Stop the reply here and send these now (Ctrl+Enter)"; n.lastChild.onclick = steerNow;
  q.appendChild(n); column.appendChild(q);
}
function takeQueue(c, m, info) {
  const items = info.pending;
  if (!items.length) return false;
  if (m.error || info.userStop) {
    const d = draft(c.id);
    d.text = [...items.map((p) => p.text), ...(d.text.trim() ? [d.text] : [])].join("\n\n");
    d.refs = items.flatMap((p) => p.refs || []).concat(d.refs);
    saveDrafts();
    if (state.activeId === c.id) loadDraft();
    return false;
  }
  const cut = info.steer && m.stopped;
  if (cut) m.steered = true;
  items.forEach((p) => c.messages.push({ id: uid(), role: "user", content: p.text, t: Date.now(), ...(p.refs && p.refs.length ? { refs: p.refs } : {}), ...(cut ? { steer: true } : {}) }));
  return true;
}

export const chatText = (content) => typeof content === "string" ? content : content.filter((p) => p.type === "text").map((p) => p.text).join("");

export async function run(c, previous) {
  if (replies.has(c.id)) return;
  abortFollow(c.id);
  const m = previous || { id: uid(), role: "assistant", content: "", t: Date.now(), tt: [] };
  if (!previous) {
    m.reply = privateKey();
    c.messages.push(m); c.updated = Date.now();
  }
  const controller = new AbortController();
  const info = { convId: c.id, msgId: m.id, controller, steer: false, userStop: false, pending: [], approvals: new Map() };
  replies.set(c.id, info);
  save(); renderHistory();
  if (state.activeId === c.id) { renderChat(); updateSend(); }

  let frame = 0, lastPaint = 0, paintCost = 0;
  const paint = () => {
    if (frame) return;
    frame = requestAnimationFrame(function tick(at) {
      if (at - lastPaint < paintCost * 3) { frame = requestAnimationFrame(tick); return; }
      frame = 0;
      if (state.activeId !== c.id) return;
      const started = performance.now();
      updateLive(m);
      lastPaint = performance.now(); paintCost = lastPaint - started;
    });
  };
  const push = (s) => {
    m.content += s;
    if (s.includes("\n") || m.tt.some((t) => !t.e)) {
      const now = sink.now ?? Date.now(); const parts = parseContent(m.content, true);
      m.tt.forEach((t) => { if (!t.e && (m.tt.length < parts.toolCount || parts.at(-1)?.type === "text")) t.e = now; });
      while (m.tt.length < parts.toolCount) m.tt.push({ s: now });
    }
    paint();
  };
  const toolIndex = new Map(), earlyRisk = new Map();
  const sink = {
    think: (s) => { const now = sink.now ?? Date.now(); m.reasoning = (m.reasoning || "") + s; m.tk = m.tk ? { s: m.tk.s, e: now } : { s: now, e: now }; paint(); },
    step: (s) => { m.reasoning = (m.reasoning || "").replace(/\s+$/, "") + "\n" + STEP_MARK + s.replace(/\s+/g, " ") + "\n\n"; paint(); },
    full: (s) => {
      const k = parseContent(m.content, false).toolCount; (m.full || (m.full = {}))[k] = s;
      try { toolIndex.set(JSON.parse(s).id, k); } catch {}
      for (const [id, risk] of earlyRisk) if (toolIndex.has(id)) { (m.risk ||= {})[toolIndex.get(id)] = risk; earlyRisk.delete(id); }
    },
    // The shell risk rating can arrive just before the call it belongs to, so it waits for the call.
    risk: (id, risk) => { if (toolIndex.has(id)) { (m.risk ||= {})[toolIndex.get(id)] = risk; paint(); } else earlyRisk.set(id, risk); },
    // What a tool returned, keyed by the same index as its arguments.
    end: (id, result) => { if (!toolIndex.has(id)) return; (m.out ||= {})[toolIndex.get(id)] = result; paint(); },
    ask: (request) => { info.approvals.set(request.id, request); renderHistory(); paint(); },
    answered: (id) => { info.approvals.delete(id); renderHistory(); paint(); },
    job: (id) => { (m.shellJobs ||= []).push(id); save(); paint(); },
    route: (routed) => { m.routed = routed; save(); renderModelPicker(); },
    by: (by) => { m.by = by; },
    shield: (shield) => { m.shield = shield; save(); },
    raise: (raised) => { if ((m.raised ||= []).length < 3) m.raised.push(raised); save(); paint(); renderModelPicker(); },
  };
  try {
    // The server builds the model request from the stored chat, so the chat (with this reply's message) goes first.
    if (!previous) {
      await saveChatNow(c);
      controller.signal.throwIfAborted();
    }
    await replayReply(m, !previous, info, push, sink);
  } catch (err) {
    if (err.name === "AbortError") m.stopped = true;
    else m.error = explainError(err);
  } finally {
    if (frame) cancelAnimationFrame(frame);
    const now = sink.ms == null ? Date.now() : m.t + sink.ms;
    m.tt.forEach((t) => { if (!t.e) t.e = now; });
    m.ms = now - m.t;
    delete m.reply;
    replies.delete(c.id);
    if (state.convs.includes(c)) {
      c.updated = Date.now();
      const next = takeQueue(c, m, info);
      if (!next && !m.stopped && (state.activeId !== c.id || document.hidden)) c.unreadReply = true;
      save();
      if (next) run(c);
      else {
        if (state.activeId === c.id) { renderChat(); updateSend(); setPresence(m.error ? "err" : ""); }
        startFollowups(c, m);
        renderHistory();
      }
    }
  }
}
