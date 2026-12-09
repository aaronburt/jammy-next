// The model backend, as the page sees it. There is none yet: the server's replies say so, and the helper calls
// (greetings, follow-ups, summaries) fall back to local text. A backend plugs in here.
export const NO_BACKEND = "No backend is configured yet. Chat will work once a model backend is connected.";

// One-shot completion for helper calls: complete(messages, { signal, effort }) resolves to the reply text.
export async function complete() {
  throw Object.assign(new Error(NO_BACKEND), { kind: "no-backend" });
}
