// App state shared between modules, and the user's settings.
import { DEFAULT_PERSONA } from "./config.js";
import { storageFailed, store, writeChats } from "./storage.js";


export let settings = Object.assign({
  model: "",
  persona: true, prompt: DEFAULT_PERSONA, name: "", aiGreet: true, aiFollow: true, thinkView: "auto", mood: "quick", flavour: "raspberry",
}, store.get("settings", {}));
export const persist = () => store.set("settings", settings);
// The standalone page kept an endpoint and API key in the browser. The server holds them now, so drop the old copies.
const standalone = ["endpoint", "key", "demo", "_ok"].filter((name) => name in settings);
if (standalone.length) { standalone.forEach((name) => delete settings[name]); persist(); }
export let ui = Object.assign({ hist: false, bench: true }, store.get("ui", {}));

// Values that several modules reassign.
export const state = {
  theme: store.get("theme", "system"),
  convs: [], // Jammy's chats, loaded from IndexedDB at boot
  activeId: null,
  query: "", // History search text
  stick: true, // keep the chat scrolled to the latest message
  restoredTop: undefined,
  searchHit: "",
  mention: null, // { items, sel, from, to, q } while the @ menu is open
};
export const replies = new Map();
export const activeReply = () => replies.get(state.activeId);
export const save = () => { writeChats(state.convs).catch(() => storageFailed("Jammy couldn't save your chats in this browser. Recent changes will be lost if you reload.")); };
export const active = () => state.convs.find((c) => c.id === state.activeId) || null;
