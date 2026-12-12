// Highlights in the chat the details the privacy shield hides: in your messages they went to the cloud model as a
// placeholder, and in replies the model wrote the placeholder and Jammy put the real value back. The page keeps the
// hidden details from /api/privacy (only with PRIVACY_SHIELD=on) and marks them after each message is drawn.
import { privacyShield } from "./config.js";

let facts = [];
let pattern = null;
const byValue = new Map();

const norm = (v) => v.split(/\s+/).filter(Boolean).join(" ").toLowerCase();
const escape = (s) => s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");

// The pieces the workspace also hides (privacy.py Shield._add_parts): each capitalised word of a hidden name, and the
// street name of a hidden address. They match only as written.
const STREET = "Street|St|Road|Rd|Lane|Ln|Avenue|Ave|Drive|Dr|Close|Way|Court|Ct|Crescent|Cres|Place|Pl|Terrace|Grove|Gardens|Square|Mews|Boulevard|Blvd";
function withParts(list) {
  const out = [...list], taken = new Set(list.map((f) => norm(f.value)));
  for (const f of list) {
    if (f.label.includes("_PART")) continue;
    let words = [];
    if (/^(PERSON|NAME|FRIEND|CONTACT)/.test(f.label)) {
      words = f.value.split(/[\s-]+/).filter((w) => w.length >= 3 && /^\p{Lu}/u.test(w) && /^\p{L}+$/u.test(w));
      if (words.length < 2) words = [];
    } else if (/^(ADDRESS|HOME|STREET|LOCATION)/.test(f.label)) {
      words = [...f.value.matchAll(new RegExp(`([A-Z][A-Za-z'-]{2,})\\s+(?:${STREET})\\b`, "g"))].map((m) => m[1]);
    }
    let n = 0;
    for (const w of words) {
      if (taken.has(norm(w))) continue;
      const letter = () => { let x = n + 1, s = ""; while (x) { const r = (x - 1) % 26; s = String.fromCharCode(65 + r) + s; x = Math.floor((x - 1) / 26); } return s; };
      while (out.some((o) => o.label === `${f.label}_PART_${letter()}`)) n++;
      out.push({ label: `${f.label}_PART_${letter()}`, value: w, chat: f.chat, exact: true });
      taken.add(norm(w));
    }
  }
  return out;
}

// The same match the workspace makes (privacy.py Shield._rebuild): longest first, any run of spaces, any case, and
// word edges where a value starts or ends with a word character.
function rebuild() {
  byValue.clear();
  const values = [...new Set(facts.map((f) => f.value.trim()).filter((v) => v.length >= 2))].sort((a, b) => b.length - a.length);
  for (const f of facts) if (!byValue.has(norm(f.value))) byValue.set(norm(f.value), f);
  // Exact pieces are matched case-sensitively: JavaScript has no inline flags, so each case-insensitive value is spelled
  // out letter by letter ([Rr][Oo]...) and the whole pattern runs case-sensitively.
  const exact = new Set(facts.filter((f) => f.exact).map((f) => f.value.trim()));
  const fold = (s) => [...s].map((ch) => (ch.toLowerCase() !== ch.toUpperCase() ? `[${escape(ch.toLowerCase())}${escape(ch.toUpperCase())}]` : escape(ch))).join("");
  pattern = values.length ? new RegExp(values.map((v) => (/^\w/.test(v) ? "(?<!\\w)" : "")
    + v.split(/\s+/).map(exact.has(v) ? escape : fold).join("\\s+") + (/\w$/.test(v) ? "(?!\\w)" : "")).join("|"), "gu") : null;
}

// Called with the list from /api/privacy whenever it is read; redraws the chat when what is hidden changed.
export function setShieldFacts(list) {
  const next = (Array.isArray(list) ? list : []).filter((f) => f?.action === "hide" && typeof f.value === "string" && typeof f.label === "string")
    .map((f) => ({ label: f.label, value: f.value, chat: f.chat_id || null }));
  const full = withParts(next);
  const same = full.length === facts.length && full.every((f, i) => f.label === facts[i].label && f.value === facts[i].value && f.chat === facts[i].chat);
  facts = full; rebuild();
  if (!same) document.dispatchEvent(new CustomEvent("jammy:shield"));
}

export async function refreshShield() {
  if (!privacyShield) return;
  try {
    const res = await fetch("/api/privacy", { signal: AbortSignal.timeout(20000) });
    if (res.ok) setShieldFacts((await res.json()).facts);
  } catch { /* the highlight is a hint: without the list, the chat shows as it did */ }
}

// `text` with each hidden detail swapped for its placeholder, as the cloud model got it (for exports).
export function redactText(text, chatId) {
  if (!pattern || !text) return text;
  return text.replace(pattern, (found) => {
    const fact = byValue.get(norm(found));
    return fact && (!fact.chat || fact.chat === chatId) ? `{{${fact.label}}}` : found;
  });
}

// Wraps each hidden detail under `root` in a <mark>. Details hidden only in another chat are left alone.
export function markShielded(root, chatId) {
  if (!pattern || !root) return;
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT, {
    acceptNode: (n) => (n.parentElement?.closest("mark.shielded, button, textarea") ? NodeFilter.FILTER_REJECT : NodeFilter.FILTER_ACCEPT),
  });
  const nodes = [];
  for (let n = walker.nextNode(); n; n = walker.nextNode()) if (n.nodeValue.trim().length >= 2) nodes.push(n);
  for (const node of nodes) {
    const text = node.nodeValue;
    pattern.lastIndex = 0;
    let at = 0, match, out = null;
    while ((match = pattern.exec(text))) {
      const fact = byValue.get(norm(match[0]));
      if (!fact || (fact.chat && fact.chat !== chatId)) continue;
      out ??= document.createDocumentFragment();
      out.append(text.slice(at, match.index));
      const mark = document.createElement("mark"); mark.className = "shielded"; mark.textContent = match[0];
      mark.dataset.real = match[0]; mark.dataset.placeholder = `{{${fact.label}}}`;
      mark.tabIndex = 0; mark.setAttribute("role", "button"); mark.setAttribute("aria-pressed", "false");
      mark.title = `Hidden from the cloud model, which saw {{${fact.label}}} in its place. Click to show it.`;
      out.append(mark);
      at = match.index + match[0].length;
    }
    if (out) { out.append(text.slice(at)); node.replaceWith(out); }
  }
}

// Clicking a highlighted detail swaps it for the placeholder the model saw, and back. It wins over a link around it
// (an email the reply made a mailto: link).
function flip(mark) {
  const showing = mark.getAttribute("aria-pressed") === "true";
  mark.textContent = showing ? mark.dataset.real : mark.dataset.placeholder;
  mark.setAttribute("aria-pressed", String(!showing));
  mark.classList.toggle("as-placeholder", !showing);
  mark.title = showing ? `Hidden from the cloud model, which saw ${mark.dataset.placeholder} in its place. Click to show it.`
    : `The cloud model saw this placeholder. Jammy keeps ${mark.dataset.real} on your side. Click to show the real value.`;
}
document.addEventListener("click", (e) => {
  const mark = e.target.closest?.("mark.shielded");
  if (!mark) return;
  e.preventDefault(); e.stopPropagation(); flip(mark);
}, true);
document.addEventListener("keydown", (e) => {
  const mark = e.target.closest?.("mark.shielded");
  if (!mark || (e.key !== "Enter" && e.key !== " ")) return;
  e.preventDefault(); e.stopPropagation(); flip(mark);
}, true);

refreshShield();
