// GET /jammy/status, behind CAMOFOX_ACCESS_KEY like every route but /health. The workspace polls it to notice
// restarts, which close every tab: `boot` changes when the container restarts (with the watchdog's reason when it
// was the watchdog), and `restarts` lists the times Camofox restarted a hung browser itself since it started.
import { randomUUID } from "node:crypto";
import { readFileSync, rmSync } from "node:fs";

const NOTE = "/tmp/jammy-watchdog.json";

export function register(app, ctx) {
  const boot = randomUUID(), startedAt = Date.now(), restarts = [];
  let previous = null;
  try {
    const note = JSON.parse(readFileSync(NOTE, "utf8"));
    if (Number.isFinite(note.at) && typeof note.reason === "string") previous = { at: note.at, reason: note.reason.slice(0, 300) };
  } catch {}
  rmSync(NOTE, { force: true });

  ctx.events.on("browser:restart", ({ reason } = {}) => {
    restarts.push({ at: Date.now(), reason: String(reason || "unknown").slice(0, 200) });
    if (restarts.length > 20) restarts.shift();
  });

  app.get("/jammy/status", (_req, res) => {
    res.set("Cache-Control", "no-store").json({ boot, startedAt, previous, restarts });
  });
}
