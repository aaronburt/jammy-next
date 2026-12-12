import { appUpdates } from "./config.js";
import { $ } from "./util.js";

const button = $("updateJammy"), status = $("updateStatus");
const label = button.textContent;
const progress = { pulling: "Checking for a newer version…", restarting: "Restarting Jammy…" };
$("updateSettings").hidden = !appUpdates;

function show(text, error = false) {
  if (status.textContent !== text) status.textContent = text;
  status.classList.toggle("err", error);
}

async function request(method, anyway = false) {
  const response = await fetch("/api/update", {
    method, headers: { "X-Jammy-Update": anyway ? "anyway" : "1" }, mode: "same-origin", cache: "no-store",
    signal: AbortSignal.timeout(8000),
  });
  if (!response.ok) throw new Error("Updater unavailable");
  return response.json();
}

const list = (names) => names.join(", ");

function finish(result) {
  const { state, services = [], detail = "" } = result;
  if (state === "updated") {
    const what = services.filter((name) => name !== "files");
    show(what.length ? `Updated ${list(what)}. Reload to use the new version.` : "Updated Jammy’s files. Reload to use the new version.");
    button.dataset.reload = "1";
    button.textContent = "Reload Jammy";
  } else if (state === "current") {
    show("Jammy is already up to date.");
  } else if (state === "busy") {
    const n = result.replies;
    show(`${n === 1 ? "A reply is" : n + " replies are"} still running, and updating would stop ${n === 1 ? "it" : "them"}.`, true);
    button.dataset.anyway = "1";
    button.textContent = "Update anyway";
  } else if (state === "restored") {
    show(`The new version of ${list(services) || "Jammy"} could not start, so Jammy went back to the previous one. ${detail}`.trim(), true);
  } else if (state === "edited") {
    show(detail || "Local edits on the server stop the update. Check the updater logs.", true);
  } else {
    show(`Could not complete the update. ${detail || "Check the updater logs on the Docker host."}`.trim(), true);
  }
}

button.onclick = async () => {
  if (button.dataset.reload) { location.reload(); return; }
  const anyway = Boolean(button.dataset.anyway);
  delete button.dataset.anyway;
  button.textContent = label;
  button.disabled = true;
  show(progress.pulling);
  try {
    let result = await request("POST", anyway);
    const deadline = Date.now() + 15 * 60 * 1000;
    while (progress[result.state] && Date.now() < deadline) {
      show(progress[result.state]);
      await new Promise((resolve) => setTimeout(resolve, 2000));
      try {
        result = await request("GET");
      } catch {
        show("Waiting for Jammy to reconnect…");
      }
    }
    finish(result);
  } catch {
    show("Could not reach the updater. Check that it’s running on the Docker host.", true);
  } finally {
    button.disabled = false;
  }
};
