import { newConv } from "./chats.js";
import { EFFORT_LABELS } from "./config.js";
import { open } from "./history.js";
import { normalizeOutputs } from "./outputs.js";
import { renderAll } from "./render.js";
import { closeNav } from "./settings.js";
import { save, state } from "./state.js";
import { pull } from "./sync.js";
import { actionButton, textElement, workField } from "./tools.js";
import { $, esc, isPhone, uid } from "./util.js";

const jobsView = $("jobsView"), jobsList = $("jobsList"), jobsForm = $("jobsForm"), jobsStatus = $("jobsStatus");
const PRESETS = [
  ["Every hour", "0 * * * *"], ["Every day at 9:00", "0 9 * * *"], ["Weekdays at 9:00", "0 9 * * 1-5"],
  ["Mondays at 9:00", "0 9 * * 1"], ["First of the month at 9:00", "0 9 1 * *"],
];
let refreshTimer;

async function api(path, init) {
  let response;
  try { response = await fetch("/api/jobs" + path, init && { ...init, headers: { "Content-Type": "application/json" } }); }
  catch { throw new Error("I can't reach the Jammy server."); }
  const body = response.status === 204 ? null : await response.json().catch(() => null);
  if (!response.ok) throw new Error(body?.error || "Jammy returned HTTP " + response.status + ".");
  return body;
}
const send = (path, method, body) => api(path, { method, body: body && JSON.stringify(body) });

function when(seconds, zone) {
  const at = new Date(seconds * 1000);
  try { return at.toLocaleString([], { weekday: "short", day: "numeric", month: "short", hour: "numeric", minute: "2-digit", timeZone: zone, timeZoneName: "short" }); }
  catch { return at.toLocaleString(); }
}

function summary(job) {
  const lines = [];
  lines.push(job.waiting ? "Waiting for your approval" : job.running ? "Running now" : !job.enabled ? (job.once && job.last_run ? "Ran once" : "Paused") : "Next: " + when(job.next_run, job.timezone));
  if (job.last_status && !job.running) lines.push("Last run: " + { ok: "finished", error: "failed", stopped: "stopped" }[job.last_status] + " " + when(job.last_run, job.timezone));
  return lines;
}

async function openResult(job) {
  if (job.chat_id) {
    await pull();
    if (state.convs.some((c) => c.id === job.chat_id)) { open(job.chat_id); return; }
  }
  // Runs from before chats were kept on the server have no chat: copy the result into a new one.
  const run = await api(`/${job.id}/runs/${job.last_run_id}`);
  const chat = newConv(), at = run.started * 1000;
  chat.title = job.name; chat.created = at; chat.updated = Date.now();
  chat.messages.push({ id: uid(), role: "user", content: run.job.prompt, t: at });
  const reply = { id: uid(), role: "assistant", content: run.content, t: at, tt: [], ms: ((run.finished || run.started) - run.started) * 1000 };
  if (run.status === "stopped") reply.stopped = true;
  if (run.status === "error") reply.error = "<b>The scheduled run failed.</b> " + esc(run.error || "");
  const outputs = normalizeOutputs(run.outputs);
  if (outputs) reply.outputs = outputs;
  chat.messages.push(reply);
  save();
  open(chat.id);
}

function jobRow(job, status, reload, edit) {
  const row = document.createElement("li");
  row.className = "job-row";
  const details = textElement("small", job.schedule + " · " + job.timezone + (job.once ? " · once" : ""));
  const state = textElement("small", summary(job).join(" · "));
  const act = (label, work) => actionButton(label, async () => {
    status.textContent = "";
    try { await work(); await reload(); } catch (err) { status.textContent = err.message; }
  });
  const buttons = document.createElement("div");
  buttons.className = "job-actions";
  const remove = actionButton("Delete", () => {
    if (remove.dataset.sure) { act("", () => send("/" + job.id, "DELETE")).click(); return; }
    remove.dataset.sure = "1"; remove.textContent = "Delete this job?";
    setTimeout(() => { delete remove.dataset.sure; remove.textContent = "Delete"; }, 4000);
  });
  buttons.append(
    job.running ? act("Stop", () => send(`/${job.id}/stop`, "POST")) : act("Run now", () => send(`/${job.id}/run`, "POST")),
    act(job.enabled ? "Pause" : "Resume", () => send("/" + job.id, "PATCH", { enabled: !job.enabled })),
    actionButton("Edit", () => edit(job)),
    remove,
  );
  // A running job's chat shows it live, with any approval it is waiting for.
  if (job.chat_id || (job.last_run_id && !job.running)) buttons.prepend(act(job.waiting ? "Review and approve" : job.chat_id ? "Open chat" : "Open result", () => openResult(job)));
  for (const b of buttons.children) b.setAttribute("aria-label", b.textContent + ": " + job.name);
  row.append(textElement("strong", job.name), details, state, buttons);
  return row;
}

function jobForm(zone, job, done, status, cancel) {
  const form = document.createElement("form");
  form.className = "task-form job-form";
  const name = document.createElement("input"); name.type = "text"; name.required = true; name.maxLength = 80; name.value = job.name || "";
  const prompt = document.createElement("textarea"); prompt.required = true; prompt.maxLength = 8000; prompt.value = job.prompt || "";
  const preset = document.createElement("select");
  preset.add(new Option("Custom", ""));
  for (const [label, cron] of PRESETS) preset.add(new Option(label, cron));
  const schedule = document.createElement("input"); schedule.type = "text"; schedule.required = true; schedule.maxLength = 100;
  schedule.value = job.schedule || PRESETS[1][1]; preset.value = PRESETS.some(([, cron]) => cron === schedule.value) ? schedule.value : "";
  preset.onchange = () => { if (preset.value) schedule.value = preset.value; };
  schedule.oninput = () => { preset.value = PRESETS.some(([, cron]) => cron === schedule.value.trim()) ? schedule.value.trim() : ""; };
  schedule.className = "mono"; schedule.spellcheck = false;
  const help = textElement("small", "Minute, hour, day of month, month, day of week. For example ");
  help.className = "help"; help.append(textElement("code", "0 9 * * 1-5"), " is 9:00 on weekdays.");
  const scheduleField = workField("jobSchedule", "Cron schedule", schedule);
  scheduleField.append(help);
  const timezone = document.createElement("input"); timezone.type = "text"; timezone.required = true; timezone.maxLength = 64; timezone.value = job.timezone || zone;
  const effort = document.createElement("select");
  for (const [key, label] of Object.entries(EFFORT_LABELS)) effort.add(new Option(label, key));
  effort.value = Object.hasOwn(EFFORT_LABELS, job.effort) ? job.effort : "auto";
  const once = document.createElement("input"); once.type = "checkbox"; once.checked = !!job.once;
  const onceLabel = document.createElement("label"); onceLabel.className = "job-once"; onceLabel.append(once, " Run once, then switch off");
  const submit = actionButton(job.id ? "Save changes" : "Add job", null, true); submit.type = "submit";
  form.append(workField("jobName", "Name", name), workField("jobPrompt", "Prompt", prompt), workField("jobPreset", "Schedule", preset),
    scheduleField, workField("jobZone", "Time zone", timezone),
    workField("jobEffort", "Reasoning effort", effort), onceLabel, submit);
  if (job.id) form.append(actionButton("Cancel", cancel));
  form.onsubmit = async (e) => {
    e.preventDefault();
    status.textContent = "";
    const body = { name: name.value, prompt: prompt.value, schedule: schedule.value, timezone: timezone.value, effort: effort.value, once: once.checked };
    try {
      if (job.id) await send("/" + job.id, "PATCH", body); else await send("", "POST", body);
      await done();
    } catch (err) { status.textContent = err.message; }
  };
  return form;
}

export async function showJobs(prefill, { push = true } = {}) {
  clearInterval(refreshTimer);
  if (push && location.hash !== "#jobs") {
    const url = new URL(location.href);
    url.hash = "jobs";
    history.pushState(history.state, "", url);
  }
  state.view = "jobs";
  renderAll();
  if (isPhone()) closeNav();
  jobsStatus.textContent = "";
  let zone = "UTC";
  const showForm = (job) => {
    const form = jobForm(zone, job, async () => { showForm({}); await load(); jobsView.scrollTop = 0; }, jobsStatus, () => showForm({}));
    jobsForm.replaceChildren(textElement("h2", job.id ? "Edit job" : "New job"), form);
    if (job.id || prefill === job) form.querySelector("input").focus();
  };
  const load = async () => {
    clearInterval(refreshTimer);
    let data;
    try { data = await api(""); }
    catch (err) { jobsList.replaceChildren(textElement("p", err.message)); jobsForm.replaceChildren(); return false; }
    zone = data.timezone;
    const heading = textElement("h2", "Your jobs");
    if (!data.jobs.length) jobsList.replaceChildren(heading, textElement("p", "No scheduled jobs yet. Add one with the form, or ask Jammy in a chat."));
    else {
      const list = document.createElement("ul"); list.className = "task-list job-list";
      for (const job of data.jobs) list.append(jobRow(job, jobsStatus, load, showForm));
      jobsList.replaceChildren(heading, list);
    }
    if (data.jobs.some((job) => job.running)) refreshTimer = setInterval(() => { if (state.view === "jobs") load(); else clearInterval(refreshTimer); }, 3000);
    return true;
  };
  if (await load()) showForm(prefill || {});
  if (prefill) jobsView.scrollTop = 0;
}
$("jobsTab").onclick = () => { if (state.view === "jobs") open(state.activeId); else showJobs().then(() => jobsView.focus({ preventScroll: true })); };
