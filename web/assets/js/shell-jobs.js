import { isPrivateKey } from "./util.js";
import { save } from "./state.js";

const statuses = {
  running: "Running",
  cancelling: "Cancelling…",
  succeeded: "Completed",
  failed: "Failed",
  timed_out: "Timed out",
  cancelled: "Cancelled",
  unavailable: "Job unavailable",
};

export function normalizeShellJobs(value) {
  return Array.isArray(value) ? [...new Set(value.filter(isPrivateKey))].slice(0, 64) : [];
}

export function normalizeShellUpdates(message) {
  return Object.fromEntries(normalizeShellJobs(message.shellJobs).flatMap((id) => {
    const update = message.shellUpdates?.[id];
    return typeof update === "string" && update ? [[id, update.slice(0, 2000)]] : [];
  }));
}

export function renderShellJobs(container, message) {
  const ids = normalizeShellJobs(message.shellJobs);
  for (const card of [...container.children]) {
    if (!ids.includes(card.dataset.jobId)) card.remove();
  }
  for (const id of ids) {
    if (![...container.children].some((card) => card.dataset.jobId === id)) {
      container.append(shellJobCard(id, message));
    }
  }
  container.hidden = !ids.length;
}

function shellJobCard(id, message) {
  const card = document.createElement("article");
  card.className = "shell-job";
  card.dataset.jobId = id;
  card.setAttribute("aria-label", "Background shell job");
  card.innerHTML = `
    <header class="shell-job-header">
      <div class="shell-job-title">
        <strong>Background command</strong>
        <code hidden></code>
      </div>
      <span class="shell-job-status" role="status">Checking status…</span>
      <button class="btn shell-job-cancel" type="button" hidden>Cancel job</button>
    </header>
    <div class="shell-job-update" hidden>
      <strong>Jammy update</strong>
      <p role="status"></p>
    </div>
    <details>
      <summary>Command logs</summary>
      <pre tabindex="0" aria-label="Command output">Waiting for command output…</pre>
      <small class="shell-job-id"></small>
    </details>`;
  const command = card.querySelector("code");
  const status = card.querySelector(".shell-job-status");
  const cancel = card.querySelector(".shell-job-cancel");
  const output = card.querySelector("pre");
  const details = card.querySelector("details");
  const update = card.querySelector(".shell-job-update");
  const updateText = update.querySelector("p");
  card.querySelector(".shell-job-id").textContent = "Job ID " + id;
  let timer, revision = 0;
  const setStatus = (text) => { if (status.textContent !== text) status.textContent = text; };
  const setUpdate = (text) => {
    if (updateText.textContent !== text) updateText.textContent = text;
    update.hidden = !text;
  };
  setUpdate(normalizeShellUpdates(message)[id] || "");

  async function refresh(method = "GET") {
    clearTimeout(timer);
    if (!card.isConnected) return;
    const request = ++revision;
    try {
      const response = await fetch("/api/shell-jobs/" + id, { method, cache: "no-store", signal: AbortSignal.timeout(12000) });
      const job = response.status === 404 ? { status: "unavailable" } : response.ok ? await response.json() : null;
      if (!job || !Object.hasOwn(statuses, job.status)) throw new Error("Job status unavailable");
      if (request !== revision || !card.isConnected) return;
      card.dataset.status = job.status;
      setStatus(statuses[job.status]);
      command.textContent = job.command || "";
      command.hidden = !job.command;
      const active = job.status === "running" || job.status === "cancelling";
      const text = job.output || (job.status === "unavailable" ? "This job is no longer available." :
        active ? "Waiting for command output…" : "The command produced no output.");
      if (output.textContent !== text) output.textContent = text;
      if (!active && document.activeElement === cancel) details.querySelector("summary").focus();
      cancel.hidden = !active;
      cancel.disabled = job.status !== "running";
      if (typeof job.reply === "string" && job.reply) {
        const text = job.reply.slice(0, 2000);
        if (message.shellUpdates?.[id] !== text) {
          (message.shellUpdates ||= {})[id] = text;
          save();
        }
        setUpdate(text);
      } else if (job.reply_error) setUpdate("Jammy couldn’t write an update. " + job.reply_error);
      else if (job.reply_pending) setUpdate("Preparing the update…");
      if (active || job.reply_pending) timer = setTimeout(refresh, 1000);
    } catch {
      if (request !== revision || !card.isConnected) return;
      setStatus(method === "DELETE" ? "Cancel request failed. Checking status…" : "Connection lost. Retrying…");
      cancel.disabled = false;
      timer = setTimeout(refresh, 2500);
    }
  }

  cancel.onclick = () => {
    cancel.disabled = true;
    setStatus("Cancelling…");
    refresh("DELETE");
  };
  queueMicrotask(refresh);
  return card;
}
