import { branchChat, editFrom } from "./chats.js";
import { regenerate } from "./composer.js";
import { STEP_MARK, jam } from "./config.js";
import { input } from "./dom.js";
import { draft, draftRefsChanged } from "./drafts.js";
import { fillFollow } from "./followups.js";
import { copyText, decorate, downloadText, parseContent, questionBody, renderMd, replyQuestion, stripTools } from "./markdown.js";
import { refChip } from "./mentions.js";
import { serveOutputs } from "./outputs.js";
import { setJam, setPresence } from "./presence.js";
import { renderApprovals } from "./approvals.js";
import { renderShellJobs } from "./shell-jobs.js";
import { markShielded } from "./shield.js";
import { active, activeReply, replies, settings, state } from "./state.js";
import { esc, secs, uid } from "./util.js";

export function msgEl(m, idx, conv) {
  const isLast = idx === conv.messages.length - 1;
  const d = document.createElement("div"); d.dataset.id = m.id;
  if (m.role === "user") {
    d.className = "msg user"; d.innerHTML = `<div class="bubble"></div>`; d.firstChild.textContent = m.content; markShielded(d.firstChild, conv.id);
    if (m.refs && m.refs.length) { const rs = document.createElement("div"); rs.className = "refs"; m.refs.forEach((r) => rs.appendChild(refChip(r))); d.insertBefore(rs, d.firstChild); }
    const lastUser = !conv.messages.slice(idx + 1).some((x) => x.role === "user");
    const actions = document.createElement("div"); actions.className = "user-actions";
    if (lastUser && !replies.has(conv.id)) { const e = document.createElement("button"); e.type = "button"; e.className = "edit"; e.textContent = "Edit"; e.onclick = () => editFrom(conv, idx); actions.appendChild(e); }
    const branch = branchAction(conv, m);
    if (branch) actions.appendChild(branch);
    if (actions.childElementCount) d.appendChild(actions);
    return d;
  }
  d.className = "msg bot" + (isLast ? " last" : "");
  d.innerHTML = `${jam()}<div class="mbody"><div class="parts"></div><div class="shell-jobs" hidden></div><div class="approvals" aria-live="polite" hidden></div><div class="foot"></div><div class="follow" hidden></div></div>`;
  fillBot(d, m, isLast); fillFollow(d, m, conv);
  return d;
}

const openState = new Map();
const isOpen = (key, dflt) => (openState.has(key) ? openState.get(key) : dflt);
function toggleOpen(key, el, btn) { const now = !el.classList.contains("open"); openState.set(key, now); el.classList.toggle("open", now); btn.setAttribute("aria-expanded", String(now)); }
const CHEV = '<svg class="chev" width="12" height="12" viewBox="0 0 12 12" aria-hidden="true"><path d="M4 2.5 7.5 6 4 9.5" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/></svg>';
function thoughtSteps(reasoning) {
  const blocks = [];
  for (const line of String(reasoning || "").split("\n")) {
    if (line.startsWith(STEP_MARK)) blocks.push({ tool: true, text: line.slice(STEP_MARK.length).trim() });
    else if (!line.trim()) blocks.push(null);
    else if (blocks.at(-1) && !blocks.at(-1).tool) blocks.at(-1).text += "\n" + line;
    else blocks.push({ tool: false, text: line });
  }
  return blocks.filter(Boolean);
}

// Long, sectioned answers fold down to their opening summary. A reply that streamed in this tab stays open.
const streamed = new Set();
function foldLong(md, m) {
  const blocks = [...md.children];
  const first = blocks.findIndex((b) => /^H[1-3]$/.test(b.tagName));
  if (first < 1 || first > 2 || blocks.slice(0, first).some((b) => !/^(P|BLOCKQUOTE)$/.test(b.tagName))) return;
  const total = md.textContent.length, lead = blocks.slice(0, first).reduce((n, b) => n + b.textContent.length, 0);
  if (total < 1400 || blocks.length - first < 3 || lead > total * 0.4) return;
  const key = "more:" + m.id;
  const rest = document.createElement("div"); rest.className = "more";
  rest.append(...blocks.slice(first));
  const titles = [...rest.querySelectorAll(":scope > h1, :scope > h2, :scope > h3")].map((h) => h.textContent.trim()).slice(0, 4);
  const button = document.createElement("button"); button.type = "button"; button.className = "more-toggle";
  const set = (open) => {
    md.classList.toggle("folded", !open); button.setAttribute("aria-expanded", String(open));
    button.innerHTML = `${CHEV}<b></b><span></span>`;
    button.querySelector("b").textContent = open ? "Show less" : "Show the full answer";
    button.querySelector("span").textContent = open ? "" : titles.join(" · ");
  };
  button.onclick = () => { const open = md.classList.contains("folded"); openState.set(key, open); set(open); if (!open) md.scrollIntoView({ block: "nearest" }); };
  md.append(rest, button);
  set(isOpen(key, streamed.has(m.id) || state.searchHit === m.id));
}

// One tool call: what was asked (the shell command, or the arguments) and what came back.
const RISK_RANK = { low: 0, medium: 1, high: 2 };
const RISK_BY = { rules: "rules", model: "the classifier model", error: "the classifier (it failed)" };
// The shell risk rating for one call: a chip in the card header and the reason in the card.
function riskChip(risk) {
  const chip = document.createElement("span");
  const failed = risk.source === "error";
  const blocked = risk.decision === "blocked";
  chip.className = "risk risk-" + (blocked ? "blocked" : failed ? "check" : risk.level);
  chip.textContent = blocked ? (failed ? "blocked · check failed" : `blocked · ${risk.level} risk`) : failed ? "check failed" : `${risk.level} risk · ${risk.source}`;
  chip.title = riskText(risk);
  return chip;
}
// What the check decided, in words: the rating, who made it, and what happened to the call.
function riskText(risk) {
  const rated = `Rated ${risk.level} by ${RISK_BY[risk.source] || "Jammy"}: ${risk.reason}`;
  const end = /[.!?]$/.test(rated) ? "" : ".";
  if (risk.decision === "blocked") return `${rated}${end} Blocked automatically (Auto), so it didn't run.`;
  if (risk.decision === "ask" || risk.ask) return `${rated}${end} It waited for your approval.`;
  return `${rated}${end}${risk.decision === "allowed" && risk.level !== "low" ? " Allowed." : ""}`;
}
function toolCard(it, full, out, dur, running, risk) {
  let call = null;
  try { call = full ? JSON.parse(full) : null; } catch {}
  const args = call && typeof call.args === "object" && call.args ? call.args : null;
  const failed = out && !out.ok;
  const el = document.createElement("div"); el.className = "call" + (failed ? " failed" : "");
  el.innerHTML = `<header><span class="ico"></span><b></b><span class="what"></span><span class="state"></span><span class="t"></span></header>`;
  el.querySelector(".ico").textContent = it.emoji; el.querySelector("b").textContent = it.name; el.querySelector(".t").textContent = dur;
  el.querySelector(".what").textContent = typeof args?.command === "string" ? "" : it.detail;
  const state = el.querySelector(".state");
  if (risk) el.querySelector(".what").after(riskChip(risk));
  if (running) { state.className = "state chip-run"; state.textContent = "running"; }
  else if (out) { state.className = "state " + (failed ? "chip-fail" : "chip-ok"); state.textContent = failed ? "failed" : "done"; }
  else state.remove();
  const section = (label, text, cls) => {
    const box = document.createElement("div"); box.className = "io " + cls;
    box.innerHTML = `<div class="io-head"><span></span><button type="button">Copy</button></div><pre></pre>`;
    box.querySelector("span").textContent = label; box.querySelector("pre").textContent = text;
    const copy = box.querySelector("button"); copy.onclick = () => copyText(text, copy);
    el.appendChild(box); return box;
  };
  if (typeof args?.command === "string") section("Command", args.command, "cmd");
  if (risk) {
    const note = document.createElement("p"); note.className = "risk-note risk-" + (risk.decision === "blocked" ? "high" : risk.source === "error" ? "check" : risk.level);
    note.textContent = riskText(risk);
    if (risk.suggestion && risk.level !== "low") {
      const safer = document.createElement("span"); safer.className = "safer";
      safer.textContent = (risk.decision === "blocked" ? "Suggested to Jammy instead: " : "Safer way: ") + risk.suggestion;
      note.appendChild(safer);
    }
    el.appendChild(note);
  }
  // A rated shell call already shows its command; any other call (an MCP tool) still shows what it was sent.
  if (!risk || typeof args?.command !== "string") {
    if (args && Object.keys(args).length) section("Input", JSON.stringify(args, null, 2), "args");
    else if (!call && full) section("Input", full, "args");
  }
  if (out) {
    const box = section(failed ? "Error" : "Output", out.text || "(no output)", "out");
    if (out.cut) { const note = document.createElement("small"); note.textContent = "Cut to the first 16 KB."; box.querySelector(".io-head span").after(note); }
  }
  return el;
}

// Pages the browser tools and read_page opened, as cards with the page title and site.
const PAGE_TOOLS = new Set(["browser_open", "browser_navigate", "read_page"]);
function pageTitle(text) {
  try { const value = JSON.parse(text); const title = value?.title ?? value?.tab?.title; return typeof title === "string" ? title : ""; } catch {}
  return /^title:\s*(.+)$/im.exec(text || "")?.[1] || "";
}
function pagesVisited(m, parts) {
  const pages = new Map();
  parts.filter((p) => p.type === "tools").flatMap((p) => p.items).forEach((it) => {
    if (!PAGE_TOOLS.has(it.name) || m.out?.[it.i]?.ok === false) return;
    let url;
    try { url = new URL(JSON.parse(m.full?.[it.i] || "{}").args?.url); } catch { return; }
    if (!/^https?:$/.test(url.protocol)) return;
    pages.set(url.href, { url, title: pageTitle(m.out?.[it.i]?.text).trim().slice(0, 140) });
  });
  if (!pages.size) return null;
  const box = document.createElement("div"); box.className = "pages";
  box.innerHTML = `<div class="pages-label">Pages visited</div><div class="pages-row"></div>`;
  [...pages.values()].slice(0, 8).forEach(({ url, title }) => {
    const host = url.hostname.replace(/^www\./, "");
    const a = document.createElement("a"); a.className = "page-card"; a.href = url.href; a.target = "_blank"; a.rel = "noopener noreferrer";
    a.innerHTML = `<span class="mono" aria-hidden="true"></span><span class="txt"><b></b><small></small></span>`;
    a.querySelector(".mono").textContent = host[0]?.toUpperCase() || "?";
    a.querySelector(".mono").dataset.hue = String([...host].reduce((n, c) => (n * 31 + c.charCodeAt(0)) % 6, 0));
    a.querySelector("b").textContent = title || decodeURIComponent(url.pathname.replace(/\/$/, "")) || host;
    a.querySelector("small").textContent = host;
    a.title = url.href;
    box.querySelector(".pages-row").appendChild(a);
  });
  return box;
}

// A live reply is rebuilt on every paint, which can be many times a second while thinking streams in. A new
// spinner starts its CSS animation from the beginning, so it would sit frozen at its first frame. Pinning every
// looping animation to the start of the document timeline makes a rebuilt one pick up where the old one was.
function keepLooping(el) {
  for (const animation of el.getAnimations({ subtree: true })) {
    if (animation.effect?.getComputedTiming().iterations === Infinity) animation.startTime = 0;
  }
}

export function fillBot(d, m, isLast) {
  renderShellJobs(d.querySelector(".shell-jobs"), m);
  const reply = activeReply();
  const live = reply?.msgId === m.id;
  if (live) streamed.add(m.id);
  const partsEl = d.querySelector(".parts");
  const raw = m.content || "";
  const pendingReply = live || !!m.reply;
  const question = isLast && !pendingReply && !m.error && !m.stopped ? replyQuestion(raw) : null;
  const parts = parseContent(question?.options.length > 1 ? raw.slice(0, question.start) : questionBody(raw, pendingReply), live);
  const tt = m.tt || [];
  const oldBody = partsEl.querySelector(".thought .body");
  const kept = oldBody ? { top: oldBody.scrollTop, end: oldBody.scrollHeight - oldBody.scrollTop - oldBody.clientHeight < 30 } : null;
  partsEl.innerHTML = "";
  let mood = live ? "think" : m.error ? "err" : "";
  let thoughtBody = null;
  const steps = thoughtSteps(m.reasoning);
  if (steps.some((step) => !step.tool)) {
    const thinking = live && !parts.length, key = "th:" + m.id, open = isOpen(key, settings.thinkView === "open" ? true : settings.thinkView === "closed" ? false : thinking);
    const box = document.createElement("div"); box.className = "thought" + (open ? " open" : "") + (thinking ? " live" : "");
    box.innerHTML = `<button type="button" aria-expanded="${open}">${CHEV}<span class="lbl"></span></button><div class="body"></div>`;
    const secsThought = m.tk && m.tk.e - m.tk.s >= 1500 ? secs(m.tk.e - m.tk.s) : "";
    box.querySelector(".lbl").textContent = thinking ? "Thinking…" : secsThought ? "Thought for " + secsThought : "Thoughts";
    thoughtBody = box.querySelector(".body");
    steps.forEach((step) => { const el = document.createElement("div"); el.className = step.tool ? "step-tool" : "step"; el.textContent = step.text.trim(); thoughtBody.appendChild(el); });
    box.firstElementChild.onclick = () => toggleOpen(key, box, box.firstElementChild);
    partsEl.appendChild(box);
  }
  parts.forEach((p, pi) => {
    const lastPart = pi === parts.length - 1;
    if (p.type === "text") {
      const el = document.createElement("div"); el.className = "md"; el.innerHTML = renderMd(p.text); decorate(el, !live); markShielded(el, active()?.id);
      if (live && lastPart) { let tail = el.lastElementChild; while (tail && /^(UL|OL)$/.test(tail.tagName) && tail.lastElementChild) tail = tail.lastElementChild; if (tail && !tail.classList.contains("codeblock") && !tail.classList.contains("tbl")) tail.classList.add("caret"); mood = "write"; }
      partsEl.appendChild(el); return;
    }
    const running = live && lastPart && !m.out?.[p.items.at(-1).i];
    const n = p.items.length, cur = p.items[n - 1];
    const total = p.items.reduce((a, it) => a + (tt[it.i] && tt[it.i].e ? tt[it.i].e - tt[it.i].s : 0), 0);
    const icons = [...new Set(p.items.map((x) => x.emoji))].slice(0, 4);
    const key = "tl:" + m.id + ":" + pi, open = isOpen(key, settings.thinkView === "open");
    const chip = document.createElement("button"); chip.type = "button"; chip.className = "tools" + (running ? " running" : "") + (open ? " open" : ""); chip.setAttribute("aria-expanded", String(open));
    chip.innerHTML = `${running ? '<span class="ring"></span>' : `<span class="stack">${icons.map((e) => `<b>${esc(e)}</b>`).join("")}</span>`}<span class="sum"></span><span class="dur"></span>${CHEV}`;
    chip.querySelector(".sum").textContent = running ? `Running ${cur.name}…` : `${n} tool${n > 1 ? "s" : ""} used`;
    chip.querySelector(".dur").textContent = !running && total ? secs(total) : "";
    // A medium or high rating is visible without opening the group.
    const worst = p.items.map((x) => m.risk?.[x.i]).filter((r) => r && r.level !== "low").sort((a, b) => RISK_RANK[b.level] - RISK_RANK[a.level])[0];
    const stopped = p.items.map((x) => m.risk?.[x.i]).filter((r) => r?.decision === "blocked").length;
    if (stopped) { const flag = document.createElement("span"); flag.className = "risk risk-blocked"; flag.textContent = stopped === 1 ? "1 blocked" : `${stopped} blocked`; flag.title = "Jammy's safety check (Auto) blocked these without running them."; chip.querySelector(".dur").after(flag); }
    else if (worst) { const flag = document.createElement("span"); flag.className = "risk risk-" + worst.level; flag.textContent = worst.level + " risk"; flag.title = worst.reason; chip.querySelector(".dur").after(flag); }
    chip.onclick = () => toggleOpen(key, chip, chip);
    if (running) mood = "tool";
    partsEl.appendChild(chip);
    const list = document.createElement("div"); list.className = "calls";
    p.items.forEach((it) => {
      const t = tt[it.i]; const dur = t && t.e ? secs(t.e - t.s) : running && it === cur ? "running…" : "";
      list.appendChild(toolCard(it, m.full?.[it.i], m.out?.[it.i], dur, running && it === cur, m.risk?.[it.i]));
    });
    partsEl.appendChild(list);
  });
  if (!live) {
    const kids = [...partsEl.children], answer = kids.filter((k) => k.classList.contains("md")).pop();
    if (answer && !kids.slice(kids.indexOf(answer) + 1).some((k) => k.classList.contains("tools"))) foldLong(answer, m);
  }
  if (thoughtBody && live && thoughtBody.clientHeight) thoughtBody.scrollTop = !kept || kept.end ? thoughtBody.scrollHeight : kept.top;
  const approvals = live ? reply.approvals : null;
  if (live && !approvals.size && (parts.length ? parts[parts.length - 1].type === "tools" : !thoughtBody)) { const t = document.createElement("div"); t.className = "typing"; t.setAttribute("aria-label", "Jammy is working"); t.innerHTML = "<i></i><i></i><i></i>"; partsEl.appendChild(t); }
  if (m.stopped) { const s = document.createElement("div"); s.className = "stopped"; s.textContent = m.steered ? "↪ interrupted to take your new messages" : "■ stopped"; partsEl.appendChild(s); }
  if (m.error) { const e = document.createElement("div"); e.className = "err-card"; e.innerHTML = m.error; partsEl.appendChild(e); }
  if (live) keepLooping(partsEl);
  setJam(d.querySelector(":scope > .jam"), mood);
  if (live) setPresence(mood);

  renderApprovals(d.querySelector(".approvals"), m, approvals || new Map());
  const foot = d.querySelector(".foot"); foot.innerHTML = "";
  d.querySelectorAll(".mbody > .pages, .mbody > .outputs").forEach((el) => el.remove());
  if (live) return;
  const pages = pagesVisited(m, parts);
  if (pages) foot.before(pages);
  const files = serveOutputs(m.outputs);
  if (files) foot.before(files);
  if (m.ms) { const s = document.createElement("span"); s.className = "stats"; s.textContent = secs(m.ms) + (parts.toolCount ? ` · ${parts.toolCount} tool${parts.toolCount > 1 ? "s" : ""}` : ""); foot.appendChild(s); }
  // What the privacy shield hid from the cloud model in the message this answers, by placeholder.
  const hidden = Array.isArray(m.shield?.hidden) ? m.shield.hidden : [];
  if (hidden.length || m.shield?.error) {
    const s = document.createElement("span"); s.className = "stats shield-note";
    s.innerHTML = '<svg width="12" height="12" aria-hidden="true"><use href="#i-shield"/></svg><span></span>';
    s.lastChild.textContent = hidden.length ? `${hidden.length} hidden` : "detector off";
    s.title = (hidden.length ? `The privacy shield sent ${hidden.join(", ")} in place of the real details.` : "")
      + (m.shield.error ? `${hidden.length ? " " : ""}Its local detector couldn't check this message, so only the fixed-format rules and your saved details applied: ${m.shield.error}` : "");
    foot.appendChild(s);
  }
  // Which model wrote the reply (older replies don't know): the name after the provider prefix. Clicking it says why:
  // the route, the router's reason, and any effort Jammy raised itself to.
  if (typeof m.by?.model === "string" && m.by.model) {
    const raised = Array.isArray(m.raised) ? m.raised.filter((r) => typeof r?.to === "string") : [];
    const effort = raised.length ? `${m.by.effort || raised[0].from || "medium"} → ${raised.at(-1).to}` : m.by.effort;
    const by = document.createElement("button"); by.type = "button"; by.className = "by";
    by.textContent = (m.routed?.change === "up" ? "↑ " : "") + m.by.model.split("/").pop() + (effort ? ` · ${effort}` : "");
    by.title = `Written by ${m.by.model}${effort ? ` with ${effort} reasoning effort` : ""}. Click for why.`;
    const why = whyPanel(m, raised);
    // Kept open across re-renders (a follow-up suggestion arriving repaints the reply).
    const show = (open) => { why.hidden = !open; by.setAttribute("aria-expanded", String(open)); if (open) openWhy.add(m.id); else openWhy.delete(m.id); };
    show(openWhy.has(m.id));
    by.onclick = () => show(why.hidden);
    foot.appendChild(by);
    foot.appendChild(why);
  }
  const copy = document.createElement("button"); copy.type = "button"; copy.innerHTML = `<svg width="14" height="14"><use href="#i-copy"/></svg><span>Copy</span>`;
  copy.onclick = () => copyText(stripTools(m.content || ""), copy.querySelector("span")); foot.appendChild(copy);
  const answer = stripTools(m.content || "");
  if (answer) {
    const download = replyAction("i-download", "Download reply", () => downloadText(answer + "\n", "jammy-reply.md"));
    const quote = replyAction("i-quote", "Quote", () => addQuote(selected || selectedReplyText(d) || answer));
    let selected = "";
    quote.title = "Quote selected text or the full reply";
    quote.addEventListener("pointerdown", () => { selected = selectedReplyText(d); });
    foot.append(download, quote);
  }
  const branch = branchAction(active(), m);
  if (branch) foot.appendChild(branch);
  if (isLast) { const re = document.createElement("button"); re.type = "button"; re.innerHTML = `<svg width="14" height="14"><use href="#i-redo"/></svg>Regenerate`; re.onclick = regenerate; foot.appendChild(re); }
}

const openWhy = new Set();

// The explanation under a reply's model label: model, route and the router's reason, and effort with any raises.
function whyPanel(m, raised) {
  const panel = document.createElement("dl"); panel.className = "why"; panel.hidden = true;
  const row = (term, text, note) => {
    const dt = document.createElement("dt"); dt.textContent = term;
    const dd = document.createElement("dd"); dd.textContent = text;
    if (note) { const small = document.createElement("small"); small.textContent = note; dd.append(document.createElement("br"), small); }
    panel.append(dt, dd);
  };
  row("Model", m.by.model);
  const r = m.routed;
  if (r && typeof r.model === "string") {
    const reason = r.reason ? `“${r.reason}”` : "";
    if (!r.route) row("Route", "none, the server default", r.error ? `The router failed: ${r.error}` : "The router didn't name a route.");
    else if (r.change === "up") row("Route", `${r.route}, moved up from ${r.from || "the default"} by this message`, reason || "The router asked for a stronger or private model.");
    else if (r.change === "stay") row("Route", `${r.route ?? "the server default"}, kept`, r.error ? `The check failed, so the chat stayed: ${r.error}` : `The router read this message as ${r.said || "the same"}${reason ? `: ${reason}` : ""}. A chat only moves up.`);
    else row("Route", `${r.route}, picked from the first message`, reason);
  } else row("Route", "not routed", "Picked in the model menu, or auto routing was off for this chat.");
  if (raised.length) for (const x of raised) row("Effort", `${x.from || "medium"} → ${x.to}, raised by Jammy`, x.reason ? `“${x.reason}”` : "");
  else if (m.by.effort) row("Effort", m.by.effort, r?.effort ? "Picked by the router." : "");
  return panel;
}

function replyAction(icon, label, click) {
  const button = document.createElement("button"); button.type = "button";
  button.innerHTML = '<svg width="14" height="14" aria-hidden="true"><use href="#' + icon + '"/></svg><span></span>';
  button.lastChild.textContent = label; button.onclick = click;
  return button;
}

function branchAction(chat, message) {
  if (!chat || message.reply) return null;
  const button = replyAction("i-branch", "Branch here", () => branchChat(chat, message));
  button.className = "branch-action";
  button.disabled = replies.has(chat.id);
  return button;
}

function selectedReplyText(message) {
  const selection = getSelection();
  if (!selection || selection.isCollapsed) return "";
  const markdownFor = (node) => (node?.nodeType === Node.ELEMENT_NODE ? node : node?.parentElement)?.closest(".md");
  const start = markdownFor(selection.anchorNode);
  return start && start === markdownFor(selection.focusNode) && message.contains(start) ? selection.toString().trim() : "";
}

function addQuote(text) {
  const limit = 4000;
  const title = text.replace(/\s+/g, " ").slice(0, 52);
  const d = draft();
  d.refs.push({ key: "quote:" + uid(), kind: "quote", title: title.length < text.trim().length ? title + "…" : title, ctx: text.slice(0, limit), cut: text.length > limit });
  draftRefsChanged(d); input.focus();
}
