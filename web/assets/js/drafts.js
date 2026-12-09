// Drafts and attachments: unsent text and files per chat, and attachment storage.
import { autosize, updateSend } from "./composer.js";
import { uploadLimit } from "./config.js";
import { composer, input } from "./dom.js";
import { handoffDialog } from "./handoff.js";
import { mentionClose, renderRefs } from "./mentions.js";
import { replies } from "./state.js";
import { idb, store } from "./storage.js";
import { $, privateKey } from "./util.js";
import { state } from "./state.js";

export const savedDrafts = store.get("drafts", null);
export const drafts = new Map(savedDrafts || []);
if (!savedDrafts) {
  const text = store.get("draft", "");
  if (text) drafts.set(store.get("active", null), { text, refs: [] });
}
export function draft(id = state.activeId) {
  if (!drafts.has(id)) drafts.set(id, { text: "", refs: [] });
  return drafts.get(id);
}
export function saveDrafts() {
  store.set("drafts", [...drafts].filter(([, d]) => d.text || d.refs.length));
}
export function moveDraft(from, to) {
  drafts.set(to, draft(from)); drafts.delete(from); saveDrafts();
}
export function loadDraft() {
  mentionClose();
  composer.classList.remove("file-drop");
  input.value = draft().text; autosize();
  showDraftFailure();
  renderRefs();
}
function showDraftFailure() {
  const failed = draft().refs.find((ref) => ref.failed);
  $("fileStatus").textContent = failed ? failed.title + " — " + failed.failed : "";
}
export function draftRefsChanged(d) {
  saveDrafts();
  if (d === draft()) { renderRefs(); updateSend(); }
}
export const refsBlocked = () => draft().refs.some((r) => r.loading || r.failed);
export const refEmoji = () => "💬";
// "file" and "image" attachments are stored in this browser and go into the prompt. An "upload" is saved by the server in
// the workspace and the prompt only names its path, so any size or type works.
export const isUpload = (r) => r.kind === "file" || r.kind === "image";
export const isWorkspaceFile = (r) => r.kind === "upload";
export const isAttachment = (r) => isUpload(r) || isWorkspaceFile(r);
export const workspacePath = /^\/[^\n\r]*\/[0-9a-f]{32}\/[^/\n\r]{1,255}$/;
export const messageText = () => input.value.trim() || (draft().refs.some(isAttachment) ? "Review the attached files." : "");
const imageType = /^image\/(?:png|jpeg|webp|gif)$/;
export const imageUrl = /^data:image\/(?:png|jpeg|webp|gif);base64,[a-z0-9+/]+={0,2}$/i;
export const textLimit = 64 * 1024, imageLimit = 4 * 1024 * 1024, composerFileLimit = 8 * 1024 * 1024;
export const chatFiles = (messages) => [...new Map(messages.flatMap((m) => (m.refs || []).filter(isUpload)).map((r) => [r.key, r])).values()];
export async function accessUploads(mode, useStore) {
  try { return await idb("files", mode, useStore); }
  catch { throw new Error("Jammy couldn't save or read the attached files."); }
}
// Attachments are stored once per file and shared by every chat, branch or draft that refers to them. Remove the ones
// nothing refers to any more. The keys are read and deleted in one transaction, so a file being saved can't slip between.
function referencedUploads() {
  const keep = new Set();
  const add = (refs) => (refs || []).forEach((r) => { if (isUpload(r) && r.key) keep.add(r.key); });
  state.convs.forEach((c) => c.messages.forEach((m) => add(m.refs)));
  drafts.forEach((d) => add(d.refs));
  replies.forEach((info) => info.pending.forEach((p) => add(p.refs)));
  return keep;
}
export function sweepUploads() {
  if (handoffDialog.open) return;
  accessUploads("readwrite", (files) => {
    const keys = files.getAllKeys();
    keys.onsuccess = () => { const keep = referencedUploads(); for (const key of keys.result) if (!keep.has(key)) files.delete(key); };
    return [keys];
  }).catch(() => {});
}

export async function loadUploads(refs) {
  if (!refs.length) return new Map();
  const values = await accessUploads("readonly", (storage) => refs.map((r) => storage.get(r.key)));
  return new Map(refs.map((r, i) => [r.key, values[i]]));
}
export async function restoreDraftRefs(d) {
  const refs = d.refs.filter((r) => r.loading);
  if (!refs.length) return;
  const files = await loadUploads(refs.filter(isUpload)).catch(() => new Map());
  for (const r of refs) {
    r.loading = false;
    if (isWorkspaceFile(r) || typeof files.get(r.key) !== "string") r.failed = "The attachment was interrupted. Remove it and add it again.";
  }
  draftRefsChanged(d);
  if (d === draft()) showDraftFailure();
}

function imageData(file, type) {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(reader.result);
    reader.onerror = () => reject(new Error("The image couldn't be read."));
    reader.readAsDataURL(file.slice(0, file.size, type));
  });
}

const sizeLabel = (bytes) => bytes >= 1024 * 1024 ? Math.round(bytes / (1024 * 1024)) + " MiB" : Math.round(bytes / 1024) + " KiB";
const documentType = /^(?:pdf|docx?|pptx?|xlsx?|zip)$/i;
const maxInlineFiles = 4, maxWorkspaceFiles = 8;

function addUploads(files) {
  const d = draft();
  const notice = $("fileStatus");
  notice.textContent = "";
  mentionClose();
  for (const file of files) {
    const extension = file.name.split(".").at(-1).toLowerCase();
    const type = file.type || ({ jpg: "image/jpeg", jpeg: "image/jpeg", png: "image/png", gif: "image/gif", webp: "image/webp" })[extension] || "";
    const image = imageType.test(type);
    const binary = documentType.test(extension) || /^(?:image|audio|video)\//.test(type);
    // Small images and small text go into the prompt. Everything else is saved in the workspace for the agent to open,
    // when the server has somewhere to put it.
    const inline = image ? file.size <= imageLimit : !binary && file.size <= textLimit;
    let error = "";
    if (!file.size) error = "The file is empty.";
    else if (!inline && !uploadLimit) error = image ? "Images can be up to 4 MiB each." : binary ? "Choose a PNG, JPEG, WebP, GIF, or UTF-8 text file." : "Text files can be up to 64 KiB each.";
    else if (!inline && file.size > uploadLimit) error = "Files can be up to " + sizeLabel(uploadLimit) + " each.";
    else if (inline) {
      const uploads = d.refs.filter(isUpload);
      if (uploads.length >= maxInlineFiles || uploads.reduce((total, r) => total + r.size, 0) + file.size > composerFileLimit) {
        error = "Attach up to four small files, with 8 MiB total per message. Larger files go to the workspace.";
      }
    } else if (d.refs.filter(isWorkspaceFile).length >= maxWorkspaceFiles) error = "Attach up to eight workspace files per message.";
    if (error) { notice.textContent = file.name + " — " + error; continue; }
    const ref = { key: privateKey(), kind: inline ? (image ? "image" : "file") : "upload", title: file.name.slice(0, 255), size: file.size, loading: true };
    d.refs.push(ref);
    saveUpload(file, type, ref, d);
  }
  draftRefsChanged(d);
}

// Sends the file to the server, which saves it in the folder the workspace shares and answers with its path there.
async function sendToWorkspace(file, ref) {
  let response;
  try { response = await fetch(`/api/uploads/${ref.key}?name=${encodeURIComponent(file.name)}`, { method: "POST", body: file }); }
  catch { throw new Error("I can't reach the Jammy server."); }
  if (!response.ok) throw new Error(response.status === 413 ? "The file is larger than this server accepts." : "The server couldn't save the file (HTTP " + response.status + ").");
  const saved = await response.json().catch(() => ({}));
  if (typeof saved.path !== "string" || !workspacePath.test(saved.path)) throw new Error("The server's answer wasn't understood.");
  ref.path = saved.path; ref.kind = "upload";
}

async function saveUpload(file, type, ref, d) {
  try {
    if (ref.kind === "upload") await sendToWorkspace(file, ref);
    else {
      let data;
      if (ref.kind === "image") data = await imageData(file, type);
      else {
        try {
          data = new TextDecoder("utf-8", { fatal: true }).decode(await file.arrayBuffer());
          if (/[\u0000-\u0008\u000e-\u001f]/.test(data)) throw new Error("binary");
        } catch {
          // Not text after all (a .jar, say): the agent can open it from the workspace instead.
          if (!uploadLimit) throw new Error("Choose a UTF-8 text file.");
          data = null;
          await sendToWorkspace(file, ref);
        }
      }
      if (data !== null && d.refs.includes(ref)) await accessUploads("readwrite", (storage) => [storage.put(data, ref.key)]);
    }
    if (ref.kind === "upload" && !d.refs.includes(ref)) removeWorkspaceFile(ref);
  } catch (err) {
    ref.failed = err.message;
    if (d === draft() && d.refs.includes(ref)) $("fileStatus").textContent = ref.title + " — " + ref.failed;
  }
  ref.loading = false; draftRefsChanged(d);
}
// Deletes a workspace file the user took off a message before sending it. Best effort: a leftover is harmless.
export function removeWorkspaceFile(ref) {
  if (isWorkspaceFile(ref) && ref.path) fetch("/api/uploads/" + ref.key, { method: "DELETE" }).catch(() => {});
}

const filePicker = $("filePicker");
$("attachFiles").onclick = () => filePicker.click();
filePicker.onchange = () => { addUploads(filePicker.files); filePicker.value = ""; };
input.addEventListener("paste", (e) => {
  const files = e.clipboardData?.files;
  if (files?.length) { e.preventDefault(); addUploads(files); }
});
composer.addEventListener("dragover", (e) => {
  if (e.dataTransfer?.types.includes("Files")) {
    e.preventDefault(); e.dataTransfer.dropEffect = "copy"; composer.classList.add("file-drop");
  }
});
composer.addEventListener("dragleave", (e) => { if (!composer.contains(e.relatedTarget)) composer.classList.remove("file-drop"); });
composer.addEventListener("drop", (e) => {
  composer.classList.remove("file-drop");
  if (e.dataTransfer?.files.length) { e.preventDefault(); addUploads(e.dataTransfer.files); }
});
