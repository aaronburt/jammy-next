// Settings → Personality lives on the server (/api/persona), because the server builds every model request.
import { persist, settings } from "./state.js";
import { clearBanner, showBanner } from "./storage.js";

let fallback = "";
export const defaultPersona = () => fallback;
const pick = ({ persona, prompt, name }) => ({ persona, prompt, name });

async function put(values) {
  const res = await fetch("/api/persona", { method: "PUT", headers: { "Content-Type": "application/json" }, body: JSON.stringify(pick(values)) });
  if (!res.ok) throw new Error((await res.json().catch(() => null))?.error || "Jammy couldn't save the persona (HTTP " + res.status + ").");
  return res.json();
}

function adopt(body) {
  if (typeof body.default === "string") fallback = body.default;
  Object.assign(settings, pick(body));
  persist();
}

// Load the saved persona. A browser that kept a custom one from before the server stored it sends it up once.
export async function loadPersona() {
  try {
    const res = await fetch("/api/persona");
    if (!res.ok) return;
    let body = await res.json();
    const custom = settings.persona === false || settings.name || (settings.prompt.trim() && settings.prompt.trim() !== body.default);
    if (!body.saved && custom) body = await put(settings);
    adopt(body);
  } catch {}
}

export async function savePersona(values) {
  try {
    adopt(await put(values));
    clearBanner("persona");
  } catch (err) {
    showBanner("persona", "Persona not saved. ", err.message);
  }
}
