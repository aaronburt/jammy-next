// Chat tools -> Export chat: the open chat as Markdown, with tool calls and their output. With the privacy shield on,
// "Export with placeholders" writes each hidden detail as the placeholder the cloud model saw ({{EMAIL_A}}), so the
// file can be shared to diagnose a chat without the real values in it.
import { privacyShield } from "./config.js";
import { downloadText, parseContent } from "./markdown.js";
import { redactText } from "./shield.js";
import { active } from "./state.js";
import { $ } from "./util.js";

const MAX_OUTPUT = 4000;

function fence(text) {
  const longest = Math.max(2, ...[...String(text).matchAll(/`+/g)].map((m) => m[0].length));
  const ticks = "`".repeat(longest + 1);
  return `${ticks}\n${text}\n${ticks}`;
}

const plain = (html) => { const d = document.createElement("div"); d.innerHTML = html; return d.textContent.trim(); };

function reply(m) {
  const out = [];
  const label = m.by?.model ? ` (${m.by.model}${m.by.effort ? ` · ${m.by.effort}` : ""})` : "";
  out.push(`## Jammy${label}`);
  if (m.reasoning?.trim()) out.push("<details><summary>Thoughts</summary>\n\n" + fence(m.reasoning.trim()) + "\n\n</details>");
  for (const part of parseContent(m.content || "", false)) {
    if (part.type === "text") { out.push(part.text.trim()); continue; }
    for (const it of part.items) {
      const result = m.out?.[it.i];
      const lines = [`**Tool: ${it.name}**${it.detail ? ` ${it.detail}` : ""}${result ? (result.ok ? "" : " (failed)") : " (no result)"}`];
      if (m.full?.[it.i]) lines.push(fence(m.full[it.i]));
      if (result?.text) {
        const text = result.text.length > MAX_OUTPUT ? result.text.slice(0, MAX_OUTPUT) + `\n… (${result.text.length - MAX_OUTPUT} more characters left out)` : result.text;
        lines.push("Output:\n" + fence(text));
      }
      out.push(lines.join("\n\n"));
    }
  }
  if (m.stopped) out.push("_(stopped)_");
  if (m.error) out.push("**Error:** " + plain(m.error));
  if (m.shield?.hidden?.length) out.push(`_Privacy shield hid ${m.shield.hidden.join(", ")} in the message before this._`);
  return out.join("\n\n");
}

export function chatMarkdown(c, placeholders) {
  // A title is cut from the first message and may end part way through a hidden detail, which no placeholder would
  // match, so the placeholder export leaves it out.
  const parts = [`# ${placeholders ? "Jammy chat" : c.title || "Chat"}`];
  parts.push(`_Exported from Jammy on ${new Date().toLocaleString()}.${placeholders
    ? " Private details the privacy shield hides are written as the placeholders the cloud model saw. Jammy's own instructions, memories and any auto-compact summary aren't included."
    : ""}_`);
  for (const m of c.messages) {
    if (m.role === "user") {
      const refs = (m.refs || []).map((r) => r.title).filter(Boolean);
      parts.push("## You\n\n" + (refs.length ? `_Attached: ${refs.join(", ")}_\n\n` : "") + (m.content || ""));
    } else parts.push(reply(m));
  }
  const text = parts.join("\n\n") + "\n";
  return placeholders ? redactText(text, c.id) : text;
}

function fileName(c, placeholders) {
  const base = (placeholders ? "chat-" + new Date().toISOString().slice(0, 10) : c.title || "chat").toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, "").slice(0, 60) || "chat";
  return `jammy-${base}${placeholders ? "-placeholders" : ""}.md`;
}

function exportChat(placeholders) {
  $("chatTools").open = false;
  const c = active();
  if (!c?.messages.length) return;
  downloadText(chatMarkdown(c, placeholders), fileName(c, placeholders));
}

$("exportBtn").onclick = () => exportChat(false);
$("exportShieldBtn").hidden = !privacyShield;
$("exportShieldBtn").onclick = () => exportChat(true);
