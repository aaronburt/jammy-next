import { accessUploads, chatFiles, imageLimit, imageUrl, isUpload, isWorkspaceFile, loadUploads, textLimit, workspacePath } from "./drafts.js";
import { abortFollow } from "./followups.js";
import { open } from "./history.js";
import { showJobs } from "./jobs.js";
import { showMcp } from "./mcp.js";
import { normalizeOutputs } from "./outputs.js";
import { normalizeShellJobs, normalizeShellUpdates } from "./shell-jobs.js";
import { active, replies } from "./state.js";
import { writeChats } from "./storage.js";
import { $, isPrivateKey, privateKey, uid } from "./util.js";
import { state } from "./state.js";

export const handoffDialog = $("handoffDialog"), handoffLink = $("handoffLink");
const handoffStatus = $("handoffStatus"), handoffFeedback = $("handoffFeedback"), handoffRetry = $("handoffRetry");
let handoffAttempt = 0, receiver;
handoffDialog.addEventListener("close", () => { handoffAttempt++; handoffLink.value = ""; });

function beginHandoff(message) {
  handoffStatus.textContent = message;
  handoffFeedback.textContent = "";
  handoffRetry.hidden = true;
  $("handoffLinkFields").hidden = true;
  if (!handoffDialog.open) handoffDialog.showModal();
  return ++handoffAttempt;
}

function handoffFailed(attempt, error, retry) {
  if (attempt !== handoffAttempt) return;
  handoffStatus.textContent = error.message;
  handoffRetry.hidden = false;
  handoffRetry.onclick = retry;
}

async function offerHandoff(c) {
  const attempt = beginHandoff("Preparing your handoff link…");
  try {
    const chat = structuredClone(c);
    delete chat.unreadReply;
    const refs = chatFiles(chat.messages);
    const files = await loadUploads(refs);
    if (refs.some((r) => typeof files.get(r.key) !== "string")) throw new Error("A file in this chat is missing from this browser.");
    const body = new Blob([JSON.stringify({ chat, files: Object.fromEntries(files) })], { type: "application/json" });
    if (body.size > 16 * 1024 * 1024) throw new Error("This chat and its files are too large for a handoff link.");
    const token = privateKey();
    const res = await fetch("/api/handoff", { method: "POST", headers: { "X-Jammy-Handoff": token }, body });
    if (!res.ok) throw new Error(res.status === 429 ? "Jammy has too many open handoff links. Try again in a few minutes." : "Jammy couldn't create this handoff link.");
    if (attempt !== handoffAttempt) return;
    const url = new URL(location.pathname, location.origin);
    url.hash = "handoff=" + token;
    handoffLink.value = url.href;
    handoffStatus.textContent = "Open this link on your other device within 10 minutes. It includes this chat and its attached files.";
    $("handoffLinkFields").hidden = false;
    $("handoffShare").hidden = typeof navigator.share !== "function";
  } catch (err) { handoffFailed(attempt, err, () => offerHandoff(c)); }
}

function handoffReceiver() {
  if (receiver) return receiver;
  try {
    receiver = sessionStorage.getItem("jammy:handoffReceiver");
    if (!isPrivateKey(receiver)) {
      receiver = privateKey();
      sessionStorage.setItem("jammy:handoffReceiver", receiver);
    }
  } catch { receiver ||= privateKey(); }
  return receiver;
}

function transferChat(raw) {
  const validId = (id) => typeof id === "string" && /^[\w.:-]{1,128}$/.test(id);
  const text = (value) => typeof value === "string" ? value : "";
  const number = (value) => Number.isFinite(value) ? value : 0;
  const timing = (entry) => ({ s: number(entry?.s), e: number(entry?.e) });
  const invalid = () => new Error("This handoff doesn't contain a valid Jammy chat.");
  if (!validId(raw?.id) || !Array.isArray(raw.messages) || !raw.messages.length) throw invalid();
  const messages = raw.messages.map((m, index) => {
    if (!validId(m?.id) || !["user", "assistant"].includes(m.role) || typeof m.content !== "string") throw invalid();
    const out = { id: m.id, role: m.role, content: m.content, t: number(m.t) || Date.now() };
    if (m.role === "user") {
      if (m.steer === true) out.steer = true;
      if (Array.isArray(m.refs)) out.refs = m.refs.map((r) => {
        if (!r || !["chat", "image", "file", "upload", "quote"].includes(r.kind)) throw invalid();
        if (isWorkspaceFile(r) && (!isPrivateKey(r.key) || !Number.isSafeInteger(r.size) || r.size < 1 || typeof r.path !== "string" || !workspacePath.test(r.path))) throw invalid();
        if (isUpload(r) && (!isPrivateKey(r.key) || !Number.isSafeInteger(r.size) || r.size < 1 || r.size > (r.kind === "image" ? imageLimit : textLimit))) throw invalid();
        return { kind: r.kind, key: text(r.key), title: text(r.title).slice(0, 255), name: text(r.name), sub: text(r.sub), ctx: text(r.ctx), size: number(r.size), cut: r.cut === true, ...(r.kind === "upload" ? { path: r.path } : {}) };
      });
      return out;
    }
    if (index === raw.messages.length - 1 && isPrivateKey(m.reply)) {
      out.reply = m.reply;
    }
    if (m.error) out.error = "An error occurred on the other device.";
    const outputs = normalizeOutputs(m.outputs);
    if (outputs) out.outputs = outputs;
    const jobs = normalizeShellJobs(m.shellJobs);
    if (jobs.length) {
      out.shellJobs = jobs;
      out.shellUpdates = normalizeShellUpdates(m);
    }
    if (m.tk) out.tk = timing(m.tk);
    if (m.full && typeof m.full === "object") out.full = Object.fromEntries(Object.entries(m.full).filter(([key, value]) => /^\d+$/.test(key) && typeof value === "string"));
    if (m.out && typeof m.out === "object") out.out = toolOutputs(m.out);
    if (m.risk && typeof m.risk === "object") out.risk = toolRisks(m.risk);
    if (Array.isArray(m.follow)) out.follow = m.follow.filter((item) => typeof item === "string").slice(0, 3);
    return { ...out, ms: number(m.ms), reasoning: text(m.reasoning), stopped: m.stopped === true, steered: m.steered === true,
      tt: Array.isArray(m.tt) ? m.tt.map(timing) : [] };
  });
  return { id: raw.id, title: text(raw.title).slice(0, 255) || "New chat", messages, created: number(raw.created), updated: number(raw.updated) };
}

export function toolRisks(value) {
  return Object.fromEntries(Object.entries(value).filter(([key, r]) => /^\d+$/.test(key) && r && ["low", "medium", "high"].includes(r.level))
    .map(([key, r]) => [key, { level: r.level, reason: typeof r.reason === "string" ? r.reason.slice(0, 300) : "", source: ["rules", "model", "error"].includes(r.source) ? r.source : "model", ask: r.ask === true }]));
}

export function toolOutputs(value) {
  return Object.fromEntries(Object.entries(value).filter(([key, result]) => /^\d+$/.test(key) && result && typeof result.text === "string")
    .map(([key, result]) => [key, { ok: result.ok !== false, text: result.text.slice(0, 16 * 1024), cut: result.cut === true }]));
}

async function restoreChat(snapshot, attempt) {
  const chat = transferChat(snapshot?.chat);
  const refs = chatFiles(chat.messages);
  const files = refs.map((r) => {
    const data = snapshot.files?.[r.key];
    const valid = typeof data === "string" && (r.kind === "image" ? data.length <= Math.ceil(r.size * 4 / 3) + 32 && imageUrl.test(data) : data.length <= r.size);
    if (!valid) throw new Error("The handoff has a missing or invalid file.");
    return [r.key, data];
  });
  const existingUploads = await loadUploads(refs);
  if (files.some(([key, data]) => existingUploads.has(key) && existingUploads.get(key) != null && existingUploads.get(key) !== data)) {
    throw new Error("A file in the handoff conflicts with an attachment already saved on this device.");
  }
  const newFiles = files.filter(([key]) => existingUploads.get(key) == null);
  if (newFiles.length) await accessUploads("readwrite", (storage) => newFiles.map(([key, data]) => storage.put(data, key)));
  if (attempt !== handoffAttempt) return;
  const local = state.convs.find((c) => c.id === chat.id);
  const prefix = (a, b) => a.messages.every((m, i) => m.id === b.messages[i]?.id);
  const running = local && replies.has(local.id);
  if (running && prefix(chat, local)) return local.id;
  let next = state.convs.slice();
  if (local && prefix(chat, local) && (local.messages.length > chat.messages.length ||
    (chat.messages.at(-1).reply && !local.messages.at(-1).reply) || (prefix(local, chat) && local.updated > chat.updated))) return local.id;
  if (local && !running && prefix(local, chat)) { abortFollow(local.id); next[next.indexOf(local)] = chat; }
  else {
    if (local) chat.id = uid();
    next.push(chat);
  }
  const before = state.convs;
  state.convs = next;
  try { await writeChats(next); }
  catch {
    if (state.convs === next) state.convs = before;
    throw new Error("This browser doesn't have enough space to save the chat.");
  }
  return chat.id;
}

async function claimHandoff(token) {
  const attempt = beginHandoff("Opening your chat…");
  try {
    const res = await fetch("/api/handoff/claim", { method: "POST",
      headers: { "X-Jammy-Handoff": token, "X-Jammy-Receiver": handoffReceiver() } });
    if (!res.ok) throw new Error(res.status === 404 ? "This link expired or was opened on another device. Create a new one from the original chat." : "Jammy couldn't open this handoff link.");
    const snapshot = await res.json();
    if (attempt !== handoffAttempt || handoffToken() !== token) return;
    const id = await restoreChat(snapshot, attempt);
    if (attempt !== handoffAttempt || handoffToken() !== token) return;
    handoffDialog.close(); open(id, undefined, true);
  } catch (err) { handoffFailed(attempt, err, () => claimHandoff(token)); }
}

$("handoffBtn").onclick = () => { const c = active(); if (c?.messages.length) offerHandoff(c); };
$("handoffCopy").onclick = async () => {
  try { await navigator.clipboard.writeText(handoffLink.value); }
  catch {
    handoffLink.focus(); handoffLink.select();
    if (!document.execCommand("copy")) { handoffFeedback.textContent = "Link selected. Copy it to send to your other device."; return; }
  }
  handoffFeedback.textContent = "Link copied.";
};
$("handoffShare").onclick = () => navigator.share({ title: "Continue in Jammy", url: handoffLink.value }).catch((err) => {
  if (err.name !== "AbortError") handoffFeedback.textContent = "Sharing couldn't open. Copy the link instead.";
});
export const handoffToken = () => location.hash.startsWith("#handoff=") && isPrivateKey(location.hash.slice(9)) ? location.hash.slice(9) : null;
export function openFromLocation() {
  const token = handoffToken();
  if (token) { claimHandoff(token); return; }
  if (handoffDialog.open) handoffDialog.close();
  if (location.hash === "#jobs") { showJobs(undefined, { push: false }); return; }
  if (location.hash === "#mcp") { showMcp({ push: false }); return; }
  const id = new URLSearchParams(location.hash.slice(1)).get("chat");
  if (id && state.convs.some((c) => c.id === id)) { open(id, undefined, true); return; }
  open(null, undefined, true);
}
addEventListener("hashchange", openFromLocation);
