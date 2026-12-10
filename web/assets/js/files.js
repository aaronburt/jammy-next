// The Files tab: files attached in the composer that were too large to send inline, so they were saved in the workspace
// under /uploads. It shows how much room they take and which chats mention each one, and deletes them. The server also
// deletes a file no chat mentions once it is older than JAMMY_UPLOAD_KEEP_DAYS; a file a chat mentions stays until it is
// deleted here.
import { uploadLimit } from "./config.js";
import { open } from "./history.js";
import { renderAll } from "./render.js";
import { closeNav } from "./settings.js";
import { state } from "./state.js";
import { actionButton, textElement } from "./tools.js";
import { $, isPhone } from "./util.js";

const tab = $("filesTab"), view = $("filesView"), list = $("filesList"), summary = $("filesSummary"), status = $("filesStatus");
tab.hidden = !uploadLimit;

export const sizeText = (bytes) => {
  if (bytes < 1024) return bytes + " B";
  const units = ["KiB", "MiB", "GiB", "TiB"];
  let value = bytes / 1024, unit = 0;
  while (value >= 1024 && unit < units.length - 1) { value /= 1024; unit++; }
  return (value < 10 ? value.toFixed(1) : Math.round(value)) + " " + units[unit];
};
const dateText = (ms) => new Date(ms).toLocaleDateString([], { day: "numeric", month: "short", year: new Date(ms).getFullYear() === new Date().getFullYear() ? undefined : "numeric" });

async function api(path = "", method = "GET") {
  let response;
  try { response = await fetch("/api/uploads" + path, { method }); }
  catch { throw new Error("I can't reach the Jammy server."); }
  if (!response.ok) throw new Error(response.status === 404 && !path ? "This Jammy server doesn't keep uploaded files. Set JAMMY_UPLOADS_DIR (the Docker setup does)." : "Jammy returned HTTP " + response.status + ".");
  return method === "GET" ? response.json() : null;
}

// Delete needs a second press; the second press names what deleting breaks.
function deleteButton(label, confirm, action) {
  const button = actionButton(label, async () => {
    if (!button.dataset.sure) {
      button.dataset.sure = "1"; button.textContent = confirm;
      setTimeout(() => { if (button.isConnected) { delete button.dataset.sure; button.textContent = label; } }, 4000);
      return;
    }
    button.disabled = true;
    await action();
  });
  return button;
}

function fileRow(file, reload) {
  const row = document.createElement("li");
  row.className = "job-row file-row";
  const head = document.createElement("div"); head.className = "mcp-head";
  head.append(textElement("strong", file.name), textElement("small", sizeText(file.size) + " · " + dateText(file.modified)));
  const path = textElement("small", file.path); path.className = "mcp-target";
  row.append(head, path);
  const used = file.chats || [];
  if (used.length) {
    const where = document.createElement("small"); where.className = "file-chats";
    where.append("In ");
    used.forEach((chat, i) => {
      if (i) where.append(", ");
      const link = document.createElement("a");
      link.href = "#chat=" + encodeURIComponent(chat.id); link.textContent = chat.title || "a chat";
      link.onclick = (e) => { e.preventDefault(); open(chat.id); };
      where.append(link);
    });
    row.append(where);
  } else if (file.chats) {
    row.append(textElement("small", file.expires ? "No chat mentions it. Deleted automatically after " + dateText(file.expires) + "." : "No chat mentions it."));
  }
  const confirm = used.length ? `Delete? ${used.length === 1 ? "A chat uses" : used.length + " chats use"} it` : "Delete file?";
  const remove = deleteButton("Delete", confirm, async () => {
    status.textContent = "";
    try { await api("/" + file.key, "DELETE"); } catch (err) { status.textContent = err.message; }
    await reload();
  });
  remove.setAttribute("aria-label", "Delete " + file.name);
  const buttons = document.createElement("div"); buttons.className = "job-actions";
  buttons.append(remove);
  row.append(buttons);
  return row;
}

export async function showFiles({ push = true } = {}) {
  if (push && location.hash !== "#files") {
    const url = new URL(location.href);
    url.hash = "files";
    history.pushState(history.state, "", url);
  }
  state.view = "files";
  renderAll();
  if (isPhone()) closeNav();
  status.textContent = "";
  const load = async () => {
    let data;
    try { data = await api(); }
    catch (err) { summary.replaceChildren(); list.replaceChildren(textElement("p", err.message)); return; }
    const unused = data.checks_chats ? data.files.filter((f) => !f.chats.length) : [];
    const lines = [data.files.length ? `${data.files.length} file${data.files.length === 1 ? "" : "s"}, ${sizeText(data.total)} in all.` : "No uploaded files."];
    if (!data.checks_chats) lines.push("Jammy can't see which chats mention a file without JAMMY_DATA_DIR, so files are only deleted here.");
    else if (data.keep_days) lines.push(`A file no chat mentions is deleted after ${data.keep_days} day${data.keep_days === 1 ? "" : "s"}. Files a chat mentions stay until you delete them.`);
    else lines.push("Files stay until you delete them (JAMMY_UPLOAD_KEEP_DAYS is 0).");
    summary.replaceChildren(...lines.map((line) => textElement("p", line)));
    if (unused.length) {
      const bytes = unused.reduce((sum, f) => sum + f.size, 0);
      const label = `Delete ${unused.length} unused (${sizeText(bytes)})`;
      summary.append(deleteButton(label, "Delete them all?", async () => {
        status.textContent = "";
        for (const file of unused) {
          try { await api("/" + file.key, "DELETE"); } catch (err) { status.textContent = err.message; break; }
        }
        await load();
      }));
    }
    if (!data.files.length) { list.replaceChildren(); return; }
    const items = document.createElement("ul"); items.className = "task-list job-list";
    for (const file of data.files) items.append(fileRow(file, load));
    list.replaceChildren(textElement("h2", "Your files"), items);
  };
  await load();
}

tab.onclick = () => { if (state.view === "files") open(state.activeId); else showFiles().then(() => view.focus({ preventScroll: true })); };
