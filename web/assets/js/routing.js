// Settings → Auto routing: how often the router picked, checked and moved chats up, and how often Jammy raised its own
// effort, from the server's log (GET /api/routing), so it is easy to tell whether escalation fires too often.
import { $ } from "./util.js";

const box = $("routingStats");
const ROWS = [
  ["replies", "Replies"],
  ["route", "Routed from the first message"],
  ["fallback", "Router failed (server default)"],
  ["check", "Later checks that kept the route"],
  ["reroute", "Moved up mid-chat"],
  ["effort", "Effort raised by Jammy"],
];
const WINDOWS = [["day", "24 h"], ["week", "7 days"], ["all", "All"]];
const KINDS = { route: "routed", fallback: "fell back", check: "kept", reroute: "moved up", effort: "effort up" };

const percent = (part, whole) => (whole ? `${Math.round((100 * part) / whole)}%` : "–");

export async function loadRouting() {
  let stats;
  try {
    const res = await fetch("/api/routing", { signal: AbortSignal.timeout(12000) });
    if (!res.ok) throw new Error(res.status === 503 ? "Set JAMMY_DATA_DIR to keep a log." : `The server returned ${res.status}.`);
    stats = await res.json();
  } catch (err) {
    box.textContent = `Can't load the routing log. ${err.message}`;
    return;
  }
  box.textContent = "";
  const table = document.createElement("table");
  const head = table.createTHead().insertRow();
  for (const label of ["", ...WINDOWS.map((w) => w[1])]) head.appendChild(document.createElement("th")).textContent = label;
  const body = table.createTBody();
  for (const [key, label] of ROWS) {
    const row = body.insertRow();
    row.insertCell().textContent = label;
    for (const [w] of WINDOWS) row.insertCell().textContent = String(stats[w]?.[key] ?? 0);
  }
  const week = stats.week || {};
  const checks = (week.check || 0) + (week.reroute || 0);
  const summary = document.createElement("p");
  summary.className = "help";
  summary.textContent = `Last 7 days: chats moved up on ${percent(week.reroute || 0, checks)} of later checks, and Jammy raised its effort on ${percent(week.effort || 0, week.replies || 0)} of replies.`;
  box.append(table, summary);
  const recent = Array.isArray(stats.recent) ? stats.recent.filter((e) => e.kind !== "check") : [];
  if (!recent.length) return;
  const details = document.createElement("details");
  details.appendChild(document.createElement("summary")).textContent = `Latest moves and raises (${recent.length})`;
  const list = details.appendChild(document.createElement("ul"));
  for (const e of recent) {
    const li = list.appendChild(document.createElement("li"));
    const when = new Date(e.at).toLocaleString([], { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" });
    li.textContent = `${when} · ${KINDS[e.kind] || e.kind}: ${e.from ? `${e.from} → ` : ""}${e.to || "?"}${e.reason ? ` (${e.reason})` : ""}`;
  }
  box.appendChild(details);
}
