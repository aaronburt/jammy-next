// The model backend, as the page sees it: the Jammy server answers chat replies (see stream.js) and one-shot helper
// completions (greetings, follow-ups, summaries) from the workspace agent. Without a backend the server says so and
// those helpers fall back to local text.
export const NO_BACKEND = "No backend is configured. Set WORKSPACE_URL and WORKSPACE_TOKEN in .env, then restart Jammy.";

// One-shot completion for helper calls: complete(messages, { signal }) resolves to the reply text.
export async function complete(messages, { signal } = {}) {
  let response;
  try {
    response = await fetch("/api/complete", { method: "POST", signal, headers: { "Content-Type": "application/json" }, body: JSON.stringify({ messages }) });
  } catch (err) {
    if (err.name === "AbortError") throw err;
    throw Object.assign(new Error("I can't reach the Jammy server."), { kind: "network" });
  }
  if (response.status === 503) throw Object.assign(new Error(NO_BACKEND), { kind: "no-backend" });
  if (!response.ok) throw Object.assign(new Error((await response.text().catch(() => "")) || "The helper request failed (HTTP " + response.status + ")."), { kind: "server" });
  return (await response.json()).text || "";
}
