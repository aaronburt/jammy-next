// Chats live on the Jammy server (/api/chats). The page keeps them in `state.convs` while it is open and writes each
// changed chat back; nothing is kept in the browser between visits, so if the server can't be reached the page says
// so with a banner rather than showing an old copy.
import { markReplyRead, selectChat } from "./history.js";
import { renderAll } from "./render.js";
import { run } from "./reply.js";
import { active, replies, state } from "./state.js";
import { clearBanner, idb, showBanner, store } from "./storage.js";

// What the server last confirmed for each chat: its revision and the JSON we sent or received.
const synced = new Map();
let lastRev = 0, loaded = false, timer = 0, busy = false, again = false, retryDelay = 0;

const serialize = (c) => JSON.stringify(c);
const chatUrl = (id) => "/api/chats/" + encodeURIComponent(id);
function fromServer(raw) {
  const { rev, ...chat } = raw;
  if (!Array.isArray(chat.messages)) chat.messages = [];
  if (!chat.pinned) delete chat.pinned;
  if (chat.source === "jammy") delete chat.source;
  return { chat, rev };
}
async function request(url, init) {
  try { return await fetch(url, init); }
  catch { throw new Error("I can't reach the Jammy server."); }
}
async function failure(res, fallback) {
  const body = await res.json().catch(() => null);
  return new Error(body?.error || fallback + " (HTTP " + res.status + ").");
}

function resumeReplies(chats) {
  for (const c of chats) {
    const last = c.messages.at(-1);
    if (last?.reply && !replies.has(c.id)) run(c, last);
  }
}

// Fetch the chats that changed on the server since the last look, and drop the ones deleted there.
export async function pull({ quiet = false } = {}) {
  let body;
  try {
    const res = await request("/api/chats?since=" + lastRev);
    if (!res.ok) throw await failure(res, "Jammy couldn't load your chats");
    body = await res.json();
  } catch (err) {
    showBanner("chats", "Chats unavailable. ", err.message + " Jammy will keep trying.");
    return false;
  }
  clearBanner("chats");
  const ids = new Set(body.ids), fresh = [];
  for (const raw of body.chats) {
    const { chat, rev } = fromServer(raw);
    const known = synced.get(chat.id);
    if (known?.rev === rev) continue;
    const index = state.convs.findIndex((c) => c.id === chat.id);
    const local = state.convs[index];
    // A chat with a reply running here, or with changes not written yet, is settled when it is written.
    if (local && (replies.has(local.id) || (known && serialize(local) !== known.json))) continue;
    synced.set(chat.id, { rev, json: serialize(chat) });
    if (local) state.convs[index] = chat; else state.convs.push(chat);
    fresh.push(chat);
  }
  let removed = false;
  for (const c of state.convs.slice()) {
    if (ids.has(c.id) || !synced.has(c.id) || replies.has(c.id)) continue;
    synced.delete(c.id);
    state.convs = state.convs.filter((other) => other !== c);
    if (state.activeId === c.id) selectChat(null, true);
    removed = true;
  }
  lastRev = Math.max(lastRev, body.rev);
  loaded = true;
  if (!quiet && (fresh.length || removed)) {
    if (markReplyRead(active())) saveChats();
    renderAll();
  }
  resumeReplies(fresh);
  return true;
}

function adopt(local, chat, rev) {
  synced.set(chat.id, { rev, json: serialize(chat) });
  const index = state.convs.indexOf(local);
  if (index >= 0) state.convs[index] = chat;
  const ids = (c) => c.messages.map((m) => m.id).join();
  // The same messages (say, both devices watched one reply finish) need no notice.
  if (ids(local) !== ids(chat)) showBanner("conflict", "Updated. ", `“${chat.title || "New chat"}” changed on another device, so Jammy loaded that version.`);
  renderAll();
}

async function pushChat(c, attempt = 0) {
  const json = serialize(c), known = synced.get(c.id);
  if (known?.json === json) return;
  const res = await request(chatUrl(c.id), {
    method: "PUT", headers: { "Content-Type": "application/json" },
    body: `{"base":${known ? known.rev : "null"},"chat":${json}}`,
  });
  if (res.ok) { synced.set(c.id, { rev: (await res.json()).rev, json }); return; }
  const running = replies.has(c.id) && attempt < 2;
  if (res.status === 409) {
    const { chat, rev } = fromServer((await res.json()).chat);
    // A reply running here is newer than anything another device has, so this copy wins.
    if (running) { synced.set(c.id, { rev, json: null }); return pushChat(c, attempt + 1); }
    if (state.convs.includes(c)) adopt(c, chat, rev);
    return;
  }
  if (res.status === 410) {
    synced.delete(c.id);
    if (running) return pushChat(c, attempt + 1);
    state.convs = state.convs.filter((other) => other !== c);
    if (state.activeId === c.id) selectChat(null, true);
    renderAll();
    return;
  }
  throw await failure(res, "Jammy couldn't save a chat");
}

async function flush() {
  timer = 0;
  if (busy) { again = true; return; }
  if (!loaded && !(await pull())) { retry(); return; }
  busy = true;
  try {
    for (const c of state.convs.slice()) await pushChat(c);
    for (const id of [...synced.keys()]) {
      if (state.convs.some((c) => c.id === id)) continue;
      const res = await request(chatUrl(id), { method: "DELETE" });
      if (!res.ok && res.status !== 404) throw await failure(res, "Jammy couldn't delete a chat");
      synced.delete(id);
    }
    retryDelay = 0;
    clearBanner("save");
  } catch (err) {
    showBanner("save", "Not saved. ", err.message + " Jammy will keep trying while this page is open.");
    retry();
  } finally {
    busy = false;
    if (again) { again = false; saveChats(); }
  }
}
function retry() {
  retryDelay = Math.min(Math.max(retryDelay * 2, 2000), 30000);
  clearTimeout(timer);
  timer = setTimeout(flush, retryDelay);
}

// Write any changes now; resolves with the ids of the chats the server has.
export async function saveNow() {
  clearTimeout(timer);
  await flush();
  return new Set(synced.keys());
}

// Write one chat now: the server builds a reply's request from the stored chat, so it must have the latest copy.
export async function saveChatNow(c) {
  await pushChat(c);
}

export function saveChats() {
  if (!timer) timer = setTimeout(flush, 50);
}

const attachmentKinds = new Set(["file", "image"]);
async function moveAttachment(key) {
  const [data] = await idb("files", "readonly", (files) => files.get(key));
  if (typeof data !== "string") return;
  const res = await request("/api/attachments/" + key, { method: "PUT", body: data });
  if (!res.ok && res.status !== 409) throw await failure(res, "Jammy couldn't save an attachment");
}

// Chats used to be kept in this browser. Move them to the server once, check they all arrived, then clear them here.
async function moveBrowserChats() {
  if (store.get("chatsMoved", false)) return;
  let chats = [];
  try {
    const [saved] = await idb("state", "readonly", (s) => s.get("convs"));
    if (typeof saved === "string") chats = JSON.parse(saved);
  } catch {}
  try {
    const legacy = JSON.parse(localStorage.getItem("jammy:convs") || "[]");
    for (const c of legacy) if (!chats.some((other) => other.id === c.id)) chats.push(c);
  } catch {}
  chats = chats.filter((c) => c && typeof c.id === "string" && Array.isArray(c.messages));
  const pins = new Map(store.get("chatPins", []));
  try {
    const keys = new Set();
    const addRefs = (refs) => (refs || []).forEach((r) => { if (attachmentKinds.has(r?.kind) && r.key) keys.add(r.key); });
    chats.forEach((c) => c.messages.forEach((m) => addRefs(m.refs)));
    (store.get("drafts", []) || []).forEach(([, d]) => addRefs(d?.refs));
    for (const key of keys) await moveAttachment(key);
    for (const c of chats) {
      if (pins.has(c.id)) c.pinned = true;
      const res = await request(chatUrl(c.id), { method: "PUT", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ base: null, chat: c }) });
      if (!res.ok && res.status !== 409) throw await failure(res, `Jammy couldn't move “${c.title || "New chat"}”`);
    }
    if (chats.length) {
      const res = await request("/api/chats");
      if (!res.ok) throw await failure(res, "Jammy couldn't check the moved chats");
      const ids = new Set((await res.json()).ids);
      if (!chats.every((c) => ids.has(c.id))) throw new Error("Some chats didn't arrive on the server.");
    }
    try {
      await idb("state", "readwrite", (s) => s.delete("convs"));
      await idb("files", "readwrite", (files) => files.clear());
    } catch {}
    localStorage.removeItem("jammy:convs");
    localStorage.removeItem("jammy:chatPins");
    store.set("chatsMoved", true);
  } catch (err) {
    showBanner("move", "Chats not moved yet. ", "Jammy couldn't move the chats saved in this browser to the server: " + err.message + " They're still in this browser, and Jammy will try again next time you open it.");
  }
}

export async function loadChats() {
  await moveBrowserChats();
  await pull({ quiet: true });
  setInterval(() => { if (!document.hidden) pull(); }, 20000);
  document.addEventListener("visibilitychange", () => { if (!document.hidden) pull(); });
  addEventListener("online", () => { pull(); saveChats(); });
}
