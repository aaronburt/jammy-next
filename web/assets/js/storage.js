import { $ } from "./util.js";

// One banner at a time; a newer problem replaces an older one, and each problem clears only its own banner.
let banner = null;
export function showBanner(key, title, message) {
  banner = { key, title, message };
  renderBanner();
}
export function clearBanner(key) {
  if (banner?.key !== key) return;
  banner = null;
  renderBanner();
}
export const storageFailed = (message) => showBanner("browser", "Not saved. ", message);
function renderBanner() {
  const slot = $("bannerSlot"); slot.replaceChildren();
  if (!banner) return;
  const box = document.createElement("div"); box.className = "banner"; box.setAttribute("role", "alert");
  const text = document.createElement("span"); const title = document.createElement("b"); title.textContent = banner.title;
  text.append(title, banner.message);
  const close = document.createElement("button"); close.type = "button"; close.textContent = "✕"; close.setAttribute("aria-label", "Dismiss");
  close.onclick = () => { banner = null; renderBanner(); };
  box.append(text, close); slot.append(box);
}
export const store = {
  get(k, d) { try { const v = localStorage.getItem("jammy:" + k); return v == null ? d : JSON.parse(v); } catch { return d; } },
  set(k, v) {
    try { localStorage.setItem("jammy:" + k, JSON.stringify(v)); }
    catch { storageFailed("This browser's storage is full or turned off, so some changes weren't saved."); }
  },
};

// Chats used to live in this IndexedDB database. It is only read now, once, to move them to the server (sync.js).
let jammyDb;
function openDb() {
  return jammyDb ||= new Promise((resolve, reject) => {
    const request = indexedDB.open("jammy-attachments", 2);
    request.onupgradeneeded = () => {
      const db = request.result;
      if (!db.objectStoreNames.contains("files")) db.createObjectStore("files");
      if (!db.objectStoreNames.contains("state")) db.createObjectStore("state");
    };
    request.onsuccess = () => { const db = request.result; db.onversionchange = () => db.close(); resolve(db); };
    request.onerror = () => reject(request.error || new Error("Jammy couldn't open storage in this browser."));
    request.onblocked = () => reject(new Error("Another Jammy tab is using an older version of this page. Reload it."));
  }).catch((err) => { jammyDb = null; throw err; });
}
export async function idb(storeName, mode, useStore) {
  const db = await openDb();
  return new Promise((resolve, reject) => {
    const tx = db.transaction(storeName, mode);
    tx.onabort = () => reject(tx.error || new Error("The browser cancelled a storage request."));
    const requests = [].concat(useStore(tx.objectStore(storeName)));
    tx.oncomplete = () => resolve(requests.map((request) => request.result));
  });
}
