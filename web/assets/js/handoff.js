import { open } from "./history.js";
import { showJobs } from "./jobs.js";
import { showFiles } from "./files.js";
import { showMemory } from "./memory.js";
import { showMcp } from "./mcp.js";
import { active } from "./state.js";
import { pull, saveNow } from "./sync.js";
import { $, isPrivateKey, privateKey } from "./util.js";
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

// The chat is already on the server, so a handoff link only has to name it. The link still works once, for ten minutes.
async function offerHandoff(c) {
  const attempt = beginHandoff("Preparing your handoff link…");
  try {
    if (!(await saveNow()).has(c.id)) throw new Error("This chat isn't saved on the server yet. Try again in a moment.");
    const token = privateKey();
    const res = await fetch("/api/handoff", { method: "POST", headers: { "X-Jammy-Handoff": token }, body: JSON.stringify({ chat_id: c.id }) });
    if (!res.ok) throw new Error(res.status === 429 ? "Jammy has too many open handoff links. Try again in a few minutes." : "Jammy couldn't create this handoff link.");
    if (attempt !== handoffAttempt) return;
    const url = new URL(location.pathname, location.origin);
    url.hash = "handoff=" + token;
    handoffLink.value = url.href;
    handoffStatus.textContent = "Open this link on your other device within 10 minutes. It opens this chat there, including a reply that is still running.";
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

async function claimHandoff(token) {
  const attempt = beginHandoff("Opening your chat…");
  try {
    const res = await fetch("/api/handoff/claim", { method: "POST",
      headers: { "X-Jammy-Handoff": token, "X-Jammy-Receiver": handoffReceiver() } });
    if (!res.ok) throw new Error(res.status === 404 ? "This link expired or was opened on another device. Create a new one from the original chat." : "Jammy couldn't open this handoff link.");
    const id = (await res.json().catch(() => null))?.chat_id;
    if (attempt !== handoffAttempt || handoffToken() !== token) return;
    await pull();
    if (attempt !== handoffAttempt || handoffToken() !== token) return;
    if (!state.convs.some((c) => c.id === id)) throw new Error("That chat isn't on the server any more.");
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
  if (location.hash === "#files") { showFiles({ push: false }); return; }
  if (location.hash === "#memory") { showMemory({ push: false }); return; }
  const id = new URLSearchParams(location.hash.slice(1)).get("chat");
  if (id && state.convs.some((c) => c.id === id)) { open(id, undefined, true); return; }
  open(null, undefined, true);
}
addEventListener("hashchange", openFromLocation);
