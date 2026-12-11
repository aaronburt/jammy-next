// Tells the user when the optional Camofox browser stops answering or restarts (its watchdog restarts a hung one),
// since a restart closes the browser tabs Jammy had open. Each restart is shown once per browser.
import { backend } from "./config.js";
import { clearBanner, showBanner, store } from "./storage.js";

const EVERY_MS = 60_000, RECENT_MS = 6 * 60 * 60 * 1000;
const time = (ms) => new Date(ms).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
let timer = null;

function stop() {
  clearInterval(timer);
  document.removeEventListener("visibilitychange", visible);
}

async function check() {
  let status;
  try {
    const response = await fetch("/api/browser", { cache: "no-store", signal: AbortSignal.timeout(15000) });
    if (response.status === 404 || response.status === 503) return stop();
    if (!response.ok) return;
    status = await response.json();
  } catch {
    return;
  }
  if (status.enabled !== true) return stop();
  if (status.state === "down" && Number.isFinite(status.down_since)) {
    showBanner("camofox-down", "Browser not responding. ", `Camofox hasn't answered since ${time(status.down_since)}. Jammy restarts it automatically after about 90 seconds, which closes its open tabs.`);
    return;
  }
  clearBanner("camofox-down");
  const events = Array.isArray(status.events) ? status.events.filter((e) => Number.isFinite(e.at) && typeof e.text === "string") : [];
  const seen = store.get("camofoxSeen", 0);
  const fresh = events.filter((e) => e.at > seen && Date.now() - e.at < RECENT_MS);
  if (events.length) store.set("camofoxSeen", Math.max(seen, ...events.map((e) => e.at)));
  const latest = fresh.at(-1);
  if (latest) showBanner("camofox-restart", "Browser restarted. ", `${latest.text} That was at ${time(latest.at)}, and its open tabs were closed. Jammy opens pages again the next time it browses.`);
}

function visible() {
  if (!document.hidden) check();
}

if (backend) {
  check();
  timer = setInterval(() => { if (!document.hidden) check(); }, EVERY_MS);
  document.addEventListener("visibilitychange", visible);
}
