// The @ picker. Typing @ attaches an earlier chat to the message: it goes in front of the message as a transcript.
import { autosize, updateSend } from "./composer.js";
import { input } from "./dom.js";
import { draft, draftRefsChanged, isAttachment, refEmoji, removeWorkspaceFile, saveDrafts } from "./drafts.js";
import { histRows, historyPattern } from "./history.js";
import { stripTools } from "./markdown.js";
import { $ } from "./util.js";
import { state } from "./state.js";

const dayWord = (t) => { if (!t) return ""; const d = new Date(t); d.setHours(0, 0, 0, 0); const today = new Date(); today.setHours(0, 0, 0, 0); const diff = Math.round((today - d) / 864e5); return diff <= 0 ? "Today" : diff === 1 ? "Yesterday" : d.toLocaleDateString([], { month: "short", day: "numeric" }); };
function mentionItems(q) {
  return histRows(historyPattern(q)).filter((r) => r.id !== state.activeId && r.local.messages.length).slice(0, 6)
    .map((r) => ({ kind: "chat", key: "c:" + r.id, title: r.title, sub: dayWord(r.at), local: r.local }));
}
function mentionUpdate() {
  const pos = input.selectionStart == null ? input.value.length : input.selectionStart;
  const m = /(^|\s)@([^\s@]{0,40})$/.exec(input.value.slice(0, pos));
  if (!m) { mentionClose(); return; }
  const q = m[2];
  const items = mentionItems(q);
  state.mention = { items, q, from: pos - q.length - 1, to: pos, sel: state.mention && state.mention.q === q ? Math.min(state.mention.sel, Math.max(0, items.length - 1)) : 0 };
  renderMention();
}
export function mentionClose() { state.mention = null; const el = $("mention"); el.hidden = true; el.innerHTML = ""; }
function renderMention() {
  const el = $("mention"); el.innerHTML = ""; el.hidden = false;
  const head = (t) => { const h = document.createElement("div"); h.className = "eyebrow"; h.textContent = t; el.appendChild(h); };
  const note = (t) => { const n = document.createElement("div"); n.className = "note"; n.textContent = t; el.appendChild(n); };
  state.mention.items.forEach((it, i) => {
    if (it.kind !== state.mention.items[i - 1]?.kind) head("Chats");
    const b = document.createElement("button"); b.type = "button"; b.className = "opt"; b.setAttribute("role", "option"); b.setAttribute("aria-selected", String(i === state.mention.sel));
    b.innerHTML = `<span class="ico"></span><span class="tx"><span class="t"></span><span class="d"></span></span>`;
    b.querySelector(".ico").textContent = refEmoji(it); b.querySelector(".t").textContent = it.title; b.querySelector(".d").textContent = it.sub || "";
    b.onmousedown = (e) => e.preventDefault(); // keep focus in the box
    b.onclick = () => mentionPick(it); b.onmousemove = () => { if (state.mention.sel !== i) { state.mention.sel = i; renderMention(); } };
    el.appendChild(b);
    if (i === state.mention.sel) setTimeout(() => b.scrollIntoView({ block: "nearest" }), 0);
  });
  if (!state.mention.items.length) note(state.mention.q ? `Nothing matches “${state.mention.q}”.` : "No earlier chats to attach yet.");
}
function mentionPick(it) {
  const v = input.value, before = v.slice(0, state.mention.from), after = v.slice(state.mention.to);
  input.value = before + after; draft().text = input.value; mentionClose(); addRef(it);
  saveDrafts(); autosize(); updateSend(); input.focus(); input.setSelectionRange(before.length, before.length);
}
export function addRef(it) {
  const d = draft();
  if (d.refs.some((r) => r.key === it.key)) return;
  const r = { key: it.key, kind: it.kind, title: it.title, name: it.name || "", sub: it.sub || "", ctx: it.ctx || "", loading: false, failed: "" };
  d.refs.push(r);
  r.ctx = transcriptOf(it.local.messages);
  draftRefsChanged(d);
}
export function transcriptOf(msgs, limit = 12000) {
  let t = msgs.map((m) => (m.role === "user" ? "Me: " + m.content : "You: " + stripTools(m.content || ""))).filter((x) => x.length > 5).join("\n\n");
  if (t.length > limit) t = "(the earlier part is left out)\n" + t.slice(-limit);
  return t;
}
export function refChip(r, removable) {
  const c = document.createElement("span"); c.className = "ref" + (r.loading ? " loading" : "") + (r.failed ? " failed" : "");
  c.innerHTML = '<i aria-hidden="true"></i><b></b>'; c.firstChild.textContent = refEmoji(r); c.lastChild.textContent = r.title;
  if (isAttachment(r)) c.firstChild.innerHTML = '<svg width="14" height="14" aria-hidden="true"><use href="#i-attach"/></svg>';
  if (r.kind === "quote") c.firstChild.innerHTML = '<svg width="14" height="14" aria-hidden="true"><use href="#i-quote"/></svg>';
  c.title = isAttachment(r) ? r.failed || r.title : r.kind === "quote" ? r.title : "Chat attached as context";
  if (removable) {
    const x = document.createElement("button"); x.type = "button"; x.className = "x"; x.setAttribute("aria-label", "Remove " + r.title); x.title = "Remove"; x.innerHTML = '<svg width="13" height="13"><use href="#i-x"/></svg>';
    x.onclick = () => {
      const d = draft();
      d.refs = d.refs.filter((a) => a !== r);
      removeWorkspaceFile(r);
      $("fileStatus").textContent = ""; draftRefsChanged(d); input.focus();
    };
    c.appendChild(x);
  }
  return c;
}
export function renderRefs() {
  const el = $("refs"), refs = draft().refs;
  el.replaceChildren(...refs.map((r) => refChip(r, true))); el.hidden = !refs.length;
}
export function takeRefs() {
  const d = draft();
  const out = d.refs.filter((r) => !r.failed && !r.loading).map(({ key, kind, title, name, sub, ctx, size, cut, path }) => ({ key, kind, title, name, sub, ctx, size, cut, path }));
  d.refs = []; $("fileStatus").textContent = ""; draftRefsChanged(d);
  return out;
}
const sizeText = (bytes) => bytes >= 1024 * 1024 ? (bytes / (1024 * 1024)).toFixed(1) + " MiB" : Math.max(1, Math.ceil(bytes / 1024)) + " KiB";
// What the model reads in front of the message
export function refPrefix(m, uploads) {
  const refs = (m.refs || []).filter((r) => ["chat", "image", "file", "upload", "quote"].includes(r.kind)); // skill and goal attachments from earlier versions are dropped
  if (!refs.length) return "";
  return refs.map((r) => {
    if (r.kind === "image") return "[Image attachment: " + JSON.stringify(r.title) + "]";
    if (r.kind === "quote") return "[Quoted reply to use as context]\n" + r.ctx + (r.cut ? "\n[Quote shortened]" : "") + "\n[End quote]";
    if (r.kind === "upload") {
      return "[File attachment: " + JSON.stringify(r.title) + ", " + sizeText(r.size) + ". It is not shown here: it is saved in the workspace at " + JSON.stringify(r.path) + " (read-only; copy it to change it). Open it with your shell if the request needs it.]";
    }
    if (r.kind === "file") {
      const header = "[Text attachment: " + JSON.stringify(r.title) + "]";
      return uploads.has(r.key) ? header + "\n" + uploads.get(r.key) + "\n[End of text attachment]" : header;
    }
    return `[Context: an earlier chat titled "${r.title}". Use it as background for my message below; don't answer it.]\n\n${r.ctx}\n\n[End of that chat.]`;
  }).join("\n\n") + "\n\n";
}
input.addEventListener("input", mentionUpdate);
input.addEventListener("click", mentionUpdate);
input.addEventListener("keyup", (e) => { if (e.key === "ArrowLeft" || e.key === "ArrowRight" || e.key === "Home" || e.key === "End") mentionUpdate(); });
input.addEventListener("blur", () => setTimeout(() => { if (document.activeElement !== input) mentionClose(); }, 150));
input.addEventListener("keydown", (e) => {
  if (!state.mention || e.isComposing) return;
  const n = state.mention.items.length;
  if (e.key === "Escape") { e.preventDefault(); e.stopPropagation(); mentionClose(); }
  else if (n && (e.key === "ArrowDown" || e.key === "ArrowUp")) { e.preventDefault(); state.mention.sel = (state.mention.sel + (e.key === "ArrowDown" ? 1 : -1) + n) % n; renderMention(); }
  else if (n && (e.key === "Enter" || e.key === "Tab") && !e.shiftKey) { e.preventDefault(); e.stopImmediatePropagation(); mentionPick(state.mention.items[state.mention.sel]); }
}, true);
