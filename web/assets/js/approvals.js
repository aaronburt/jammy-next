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
      if (request.privacy) privacyCard(card, request);
      else if (request.tool === "run_with_secrets") scriptCard(card, request);
      else toolCard(card, request);
      for (const button of card.querySelectorAll("button")) button.onclick = () => decide(m, id, button.dataset.choice);
      box.appendChild(card);
    }
    for (const button of card.querySelectorAll("button")) button.disabled = !!request.sending;
    const error = card.querySelector(".approval-error");
    if (error.textContent !== (request.error || "")) error.textContent = request.error || "";
    error.hidden = !request.error;
  }
}

function toolCard(card, request) {
  const tool = !!request.tool;
  card.setAttribute("aria-label", tool ? "Tool call approval" : "Command approval");
  card.innerHTML = '<h3></h3><p class="approval-reason"></p><p class="approval-wait" hidden></p><pre></pre><div class="question-options"><button type="button" class="btn" data-choice="once">Approve once</button><button type="button" class="btn" data-choice="deny">Deny</button></div><p class="approval-error" role="status" hidden></p>';
  // An MCP tool acts outside the workspace, so the card names the server and the tool and shows what it would be sent.
  card.querySelector("h3").textContent = request.own ? `Let Jammy use ${request.tool}${request.label ? `: ${request.label}` : ""}?`
    : tool ? `Let ${request.server || "this MCP server"} run ${request.label}?` : "Run this command?";
  card.querySelector("pre").textContent = tool ? JSON.stringify(request.args, null, 2) : request.command;
  card.querySelector(".approval-reason").textContent = request.level ? `Rated ${request.level} risk: ${request.reason}` : request.reason;
  waitNote(card, request);
}

// A script that would run with saved secrets. The values never reach the page; the script is what to read, since the
// agent wrote it and it could print or send them. "Always" trusts this exact script with these secrets from now on.
function scriptCard(card, request) {
  card.classList.add("script-card");
  card.setAttribute("aria-label", "Script approval");
  card.innerHTML = '<h3></h3><p class="leak-light"><span class="light-dot" aria-hidden="true"></span><b></b> <span class="leak-why"></span></p><p class="approval-wait" hidden></p><pre></pre><div class="question-options"><button type="button" class="btn" data-choice="once">Run once</button><button type="button" class="btn" data-choice="always" title="Trust this exact script from now on. Remove it under Connections → Secrets.">Always allow</button><button type="button" class="btn" data-choice="deny">Deny</button></div><p class="approval-error" role="status" hidden></p>';
  const names = request.secrets.length ? request.secrets.join(", ") : "no secrets";
  card.querySelector("h3").textContent = `Run ${request.label && request.label !== "a script" ? `“${request.label}”` : "this script"} with ${names}?`;
  card.querySelector("pre").textContent = request.script;
  // The leak check's verdict as a traffic light. Red scripts are blocked before they get a card.
  const light = card.querySelector(".leak-light");
  light.classList.add("light-" + request.light);
  light.querySelector("b").textContent = request.light === "green" ? "No leak found." : "Not sure it's safe.";
  light.querySelector(".leak-why").textContent = request.reason;
  waitNote(card, request);
}

function waitNote(card, request) {
  if (request.unattended && request.expires) {
    const until = new Date(request.expires * 1000).toLocaleString([], { weekday: "short", hour: "numeric", minute: "2-digit" });
    const wait = card.querySelector(".approval-wait");
    wait.textContent = `A scheduled job is waiting for your answer until ${until}. After that it's denied and the job carries on without it.`;
    wait.hidden = false;
  }
}

// The privacy shield's card: a detail in the user's own message that may be private, before anything is sent.
function privacyCard(card, request) {
  card.classList.add("privacy-card");
  card.setAttribute("aria-label", "Private detail check");
  card.innerHTML = '<h3>Keep this private?</h3><pre></pre><p class="approval-reason"></p><p class="approval-wait" hidden></p><div class="question-options"><button type="button" class="btn" data-choice="hide">Hide it</button><button type="button" class="btn" data-choice="allow">Send as is</button></div><p class="approval-error" role="status" hidden></p>';
  card.querySelector("pre").textContent = request.label;
  card.querySelector(".approval-reason").textContent = `${request.reason} Hidden, the cloud model sees a placeholder and Jammy puts the real one back here. Either way Jammy remembers your answer; change it in Settings → Privacy shield.`;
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
