// Scheduled jobs: the Jobs dialog (list, create, edit, pause, run now, stop, delete) and opening a run's result as a chat.
// The server owns the jobs and runs them with no browser attached (server/src/jobs.rs).
import { newConv } from "./chats.js";
import { LEVEL_LABELS } from "./config.js";
import { open } from "./history.js";
import { normalizeOutputs } from "./outputs.js";
import { save } from "./state.js";
import { actionButton, openWork, textElement, workField } from "./tools.js";
import { $, esc, uid } from "./util.js";

const workDialog = $("workDialog"), workContent = $("workContent");
const PRESETS = [
  ["Every hour", "0 * * * *"], ["Every day at 9:00", "0 9 * * *"], ["Weekdays at 9:00", "0 9 * * 1-5"],
  ["Mondays at 9:00", "0 9 * * 1"], ["First of the month at 9:00", "0 9 1 * *"],
];
let refresh; // polls while a job runs and the dialog is open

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
  lines.push(job.running ? "Running now" : !job.enabled ? (job.once && job.last_run ? "Ran once" : "Paused") : "Next: " + when(job.next_run, job.timezone));
  if (job.last_status && !job.running) lines.push("Last run: " + { ok: "finished", error: "failed", stopped: "stopped" }[job.last_status] + " " + when(job.last_run, job.timezone));
  return lines;
}

// A finished run becomes a chat in History: the job's prompt, then what the agent answered.
async function openResult(job) {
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
  if (workDialog.open) workDialog.close();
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
    remove.dataset.sure = "1"; remove.textContent = "Delete job and results?";
    setTimeout(() => { delete remove.dataset.sure; remove.textContent = "Delete"; }, 4000);
  });
  buttons.append(
    job.running ? act("Stop", () => send(`/${job.id}/stop`, "POST")) : act("Run now", () => send(`/${job.id}/run`, "POST")),
    act(job.enabled ? "Pause" : "Resume", () => send("/" + job.id, "PATCH", { enabled: !job.enabled })),
    actionButton("Edit", () => edit(job)),
    remove,
  );
  if (job.last_run_id && !job.running) buttons.prepend(act("Open result", () => openResult(job)));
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
  const level = document.createElement("select");
  for (const [key, label] of Object.entries(LEVEL_LABELS)) level.add(new Option(label, key));
  level.value = Object.hasOwn(LEVEL_LABELS, job.level) ? job.level : "quick";
  const once = document.createElement("input"); once.type = "checkbox"; once.checked = !!job.once;
  const onceLabel = document.createElement("label"); onceLabel.className = "job-once"; onceLabel.append(once, " Run once, then switch off");
  const submit = actionButton(job.id ? "Save changes" : "Add job", null, true); submit.type = "submit";
  form.append(workField("jobName", "Name", name), workField("jobPrompt", "Prompt", prompt), workField("jobPreset", "Schedule", preset),
    scheduleField, workField("jobZone", "Time zone", timezone),
    workField("jobLevel", "Thinking level", level), onceLabel, submit);
  if (job.id) form.append(actionButton("Cancel", cancel));
  form.onsubmit = async (e) => {
    e.preventDefault();
    status.textContent = "";
    const body = { name: name.value, prompt: prompt.value, schedule: schedule.value, timezone: timezone.value, level: level.value, once: once.checked };
    try {
      if (job.id) await send("/" + job.id, "PATCH", body); else await send("", "POST", body);
      await done();
    } catch (err) { status.textContent = err.message; }
  };
  return form;
}

// Opens the dialog. `prefill` ({ name, prompt, level }) starts a new job from a saved task.
export async function jobsDialog(prefill) {
  openWork("Scheduled jobs");
  clearInterval(refresh);
  const status = textElement("p", "");
  status.setAttribute("role", "status");
  const listBox = document.createElement("div"), formBox = document.createElement("div");
  workContent.append(listBox, formBox, status);
  let zone = "UTC";
  const showForm = (job) => {
    const form = jobForm(zone, job, async () => { showForm({}); await load(); workDialog.scrollTop = 0; }, status, () => showForm({}));
    formBox.replaceChildren(textElement("h3", job.id ? "Edit job" : "New job"), form);
    if (job.id) form.querySelector("input").focus();
  };
  const load = async () => {
    clearInterval(refresh);
    let data;
    try { data = await api(""); }
    catch (err) { listBox.replaceChildren(textElement("p", err.message)); formBox.replaceChildren(); return false; }
    zone = data.timezone;
    if (!data.jobs.length) listBox.replaceChildren(textElement("p", "No scheduled jobs yet. A job runs its prompt on a schedule with nobody watching, and keeps its last results here."));
    else {
      const list = document.createElement("ul"); list.className = "task-list job-list";
      for (const job of data.jobs) list.append(jobRow(job, status, load, showForm));
      listBox.replaceChildren(list);
    }
    // While a job runs, keep its row current. Only the list is redrawn, never a form being typed in.
    if (data.jobs.some((job) => job.running)) refresh = setInterval(() => { if (workDialog.open) load(); else clearInterval(refresh); }, 3000);
    return true;
  };
  if (await load()) showForm(prefill || {});
}
workDialog.addEventListener("close", () => clearInterval(refresh));
$("jobsBtn").onclick = () => jobsDialog();
