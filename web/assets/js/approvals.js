// Approval cards: a risky shell command waits in the live reply until you approve or deny it.
import { renderHistory } from "./history.js";
import { updateLive } from "./render.js";
import { activeReply, replies, state } from "./state.js";

export function renderApprovals(box, m, pending) {
  box.hidden = !pending.size;
  for (const card of [...box.children]) if (!pending.has(card.dataset.approval)) card.remove();
  const shown = new Map([...box.children].map((card) => [card.dataset.approval, card]));
  for (const [id, request] of pending) {
    let card = shown.get(id);
    if (!card) {
      card = document.createElement("section");
      card.className = "approval-card";
      card.dataset.approval = id;
      card.setAttribute("aria-label", "Command approval");
      card.innerHTML = '<h3>Run this command?</h3><p class="approval-reason"></p><pre></pre><div class="question-options"><button type="button" class="btn" data-choice="once">Approve once</button><button type="button" class="btn" data-choice="deny">Deny</button></div><p class="approval-error" role="status" hidden></p>';
      card.querySelector("pre").textContent = request.command;
      card.querySelector(".approval-reason").textContent = `Rated ${request.level} risk: ${request.reason}`;
      for (const button of card.querySelectorAll("button")) button.onclick = () => decide(m, id, button.dataset.choice);
      box.appendChild(card);
    }
    for (const button of card.querySelectorAll("button")) button.disabled = !!request.sending;
    const error = card.querySelector(".approval-error");
    if (error.textContent !== (request.error || "")) error.textContent = request.error || "";
    error.hidden = !request.error;
  }
}

async function decide(m, id, choice) {
  const info = activeReply(), request = info?.approvals.get(id);
  if (info?.msgId !== m.id || !request || request.sending) return;
  request.sending = true;
  delete request.error;
  if (state.activeId === info.convId) updateLive(m);
  try {
    const res = await fetch("/api/reply/approval", {
      method: "POST", headers: { "Content-Type": "application/json", "X-Jammy-Reply": m.reply },
      body: JSON.stringify({ id, choice }),
      signal: AbortSignal.timeout(12000),
    });
    // 410: someone already answered it, or it expired. Either way the card has nothing left to ask.
    if (res.ok || res.status === 410) info.approvals.delete(id);
    else request.error = "Couldn’t send your decision. Try again.";
  } catch {
    request.error = "Couldn’t reach Jammy. Try again.";
  } finally {
    request.sending = false;
    if (replies.get(info.convId) === info) {
      if (!info.approvals.has(id)) renderHistory();
      if (state.activeId === info.convId) updateLive(m);
    }
  }
}
