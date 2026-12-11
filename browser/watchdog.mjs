// Runs Camofox and restarts it when it stops answering. Camofox restarts a hung browser itself, but not when its own
// server is stuck or a browser restart fails, and Docker never restarts an unhealthy container. So after HANG_SECONDS
// without a healthy /health this kills Camofox and its browser and exits; `restart: unless-stopped` starts it again.
// The reason is left in NOTE (the container's own /tmp survives a restart) for the jammy plugin to report.
import { spawn } from "node:child_process";
import { writeFileSync } from "node:fs";

const HEALTH = `http://127.0.0.1:${process.env.CAMOFOX_PORT || process.env.PORT || 9377}/health`;
const NOTE = "/tmp/jammy-watchdog.json";
const EVERY_MS = 15_000, TIMEOUT_MS = 10_000, START_GRACE_MS = 90_000, HANG_SECONDS = 90;

const log = (level, msg, fields = {}) =>
  process.stderr.write(JSON.stringify({ ts: new Date().toISOString(), level, msg, ...fields }) + "\n");

// Its own process group, so one signal also reaches the Firefox processes it started.
const child = spawn(process.execPath, ["server.js"], { stdio: "inherit", detached: true });
const started = Date.now();
let healthySince = null, lastHealthy = started, stopping = false;

child.on("exit", (code, signal) => {
  clearInterval(timer);
  if (!stopping) log("error", "camofox exited", { code, signal });
  process.exit(stopping ? 0 : code ?? 1);
});

for (const signal of ["SIGTERM", "SIGINT"]) {
  process.on(signal, () => {
    stopping = true;
    try { process.kill(-child.pid, signal); } catch {}
    setTimeout(() => { try { process.kill(-child.pid, "SIGKILL"); } catch {} }, 8_000).unref();
  });
}

async function healthy() {
  try {
    const response = await fetch(HEALTH, { signal: AbortSignal.timeout(TIMEOUT_MS) });
    await response.body?.cancel();
    return response.ok;
  } catch {
    return false;
  }
}

const timer = setInterval(async () => {
  if (stopping) return;
  if (await healthy()) {
    lastHealthy = Date.now();
    healthySince ??= lastHealthy;
    return;
  }
  // A slow first launch gets a grace period; after that, HANG_SECONDS of failed checks means it is stuck.
  const now = Date.now(), quiet = (now - lastHealthy) / 1000;
  if (healthySince === null && now - started < START_GRACE_MS) return;
  if (quiet < HANG_SECONDS) return;
  const reason = `Camofox stopped responding for ${Math.round(quiet)} seconds, so the watchdog restarted it.`;
  log("error", "camofox unresponsive, restarting", { seconds: Math.round(quiet) });
  try { writeFileSync(NOTE, JSON.stringify({ at: now, reason })); } catch {}
  stopping = true;
  try { process.kill(-child.pid, "SIGKILL"); } catch {}
  process.exit(1);
}, EVERY_MS);
