import { DEFAULT_PERSONA, PREVIOUS_PERSONAS } from "./config.js";
import { storageFailed, store, writeChats } from "./storage.js";

export let settings = Object.assign({
  model: "",
  persona: true, prompt: DEFAULT_PERSONA, name: "", aiGreet: true, aiFollow: true, thinkView: "auto", mood: "quick", flavour: "raspberry",
}, store.get("settings", {}));
export const persist = () => store.set("settings", settings);
const REMOVED_SETTINGS = ["endpoint", "key", "demo", "_ok"];
const leftovers = REMOVED_SETTINGS.filter((name) => name in settings);
if (leftovers.length) { leftovers.forEach((name) => delete settings[name]); persist(); }
if (PREVIOUS_PERSONAS.includes(settings.prompt?.trim())) { settings.prompt = DEFAULT_PERSONA; persist(); }
export let ui = Object.assign({ hist: false, bench: true }, store.get("ui", {}));

export const state = {
  theme: store.get("theme", "system"),
  convs: [],
  view: "chat",
  activeId: null,
  query: "",
  stick: true,
  restoredTop: undefined,
  searchHit: "",
  safety: null, // the shell command check from /api/safety: { mode, setting, default, ask_at, model, can_save }
  mention: null,
};
export const replies = new Map();
export const activeReply = () => replies.get(state.activeId);
export const save = () => { writeChats(state.convs).catch(() => storageFailed("Jammy couldn't save your chats in this browser. Recent changes will be lost if you reload.")); };
export const active = () => state.convs.find((c) => c.id === state.activeId) || null;
