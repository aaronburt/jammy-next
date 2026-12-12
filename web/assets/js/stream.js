import { normalizeOutputs } from "./outputs.js";
import { refreshShield } from "./shield.js";
import { settings } from "./state.js";
import { esc, isPrivateKey } from "./util.js";

// The server builds the model request from the stored chat; the page says which message to answer and how.
function chatRequest(signal, chatId, messageId) {
  return {
    method: "POST", signal,
    headers: { "Content-Type": "application/json", "Accept": "text/event-stream" },
    body: JSON.stringify({ ...(settings.model ? { model: settings.model } : {}), ...(settings.effort ? { effort: settings.effort } : {}), chat_id: chatId, message_id: messageId }),
  };
}

const replyHttp = (status, message = "") => Object.assign(new Error(message), { kind: "http", status });
const jammyHttp = (status) => new Error("Jammy's reply service returned HTTP " + status + ".");
const replyMissing = () => Object.assign(new Error("Jammy no longer has this live reply."), { kind: "reply-missing" });

export async function replayReply(m, start, info, push, sink) {
  const path = "/api/reply";
  const headers = { "X-Jammy-Reply": m.reply };
  let connection, offset = 0, delay = 500, missing = 0, cancelled = false;
  let status, payload = "";
  const wake = info.wake = () => connection?.abort();
  const foreground = () => { if (!document.hidden) wake(); };
  const restored = (e) => { if (e.persisted) wake(); };
  document.addEventListener("visibilitychange", foreground);
  addEventListener("online", wake);
  addEventListener("pageshow", restored);
  try {
    if (start) {
      const starting = new AbortController();
      const timer = setTimeout(() => starting.abort(), 30000);
      const init = chatRequest(starting.signal, info.convId, info.msgId);
      Object.assign(init.headers, headers);
      let response;
      try { response = await fetch(path, init).catch(() => null); }
      finally { clearTimeout(timer); }
      if (response && !response.ok && response.status < 500) {
        const reason = (await response.json().catch(() => null))?.error;
        throw reason ? new Error(reason) : jammyHttp(response.status);
      }
    }
    for (;;) {
      connection = new AbortController();
      let timer, reader;
      const heartbeat = () => {
        clearTimeout(timer);
        timer = setTimeout(wake, 30000);
      };
      const request = (url, method) => {
        heartbeat();
        return fetch(url, { method, headers, signal: connection.signal }).catch(() => null);
      };
      try {
        let check = true;
        if ((info.userStop || info.steer) && !cancelled) {
          const stopped = await request(path, "DELETE");
          if (stopped?.ok) cancelled = true;
          else if (stopped && stopped.status !== 404 && stopped.status < 500) throw jammyHttp(stopped.status);
          check = cancelled || stopped?.status === 404;
        }
        const res = check && await request(path + "?offset=" + offset, "GET");
        if (res?.status === 404) {
          if (offset || ++missing >= 4) throw replyMissing();
        } else if (res?.ok && (info.userStop || info.steer) && !cancelled) {
          res.body?.cancel().catch(() => {});
        } else if (res?.ok) {
          if (!res.headers.get("content-type")?.includes("text/event-stream") || !res.body) throw replyMissing();
          missing = 0;
          reader = res.body.getReader();
          const decode = new TextDecoder();
          let buffer = "";
          for (;;) {
            const { value, done } = await reader.read().catch(() => ({ done: true }));
            if (done) break;
            heartbeat();
            buffer += decode.decode(value, { stream: true });
            let end;
            while ((end = buffer.indexOf("\n")) !== -1) {
              const row = buffer.slice(0, end);
              buffer = buffer.slice(end + 1);
              if (!row.startsWith("data: ")) continue;
              const event = JSON.parse(row.slice(6));
              offset++;
              delay = 500;
              if (event.type === "start") {
                ({ status } = event);
                if (status >= 200 && status < 300) {
                  m.content = ""; m.tt = []; delete m.reasoning; delete m.tk; delete m.full; delete m.out; delete m.risk; delete m.shellJobs; delete m.routed; delete m.by; delete m.raised; info.approvals.clear();
                }
              } else if (event.type === "data") {
                sink.now = m.t + event.ms;
                if (status < 200 || status >= 300) payload = (payload + event.text).slice(0, 400);
                else handleEvent(event.text, push, sink);
              } else {
                sink.ms = event.ms;
                sink.now = m.t + event.ms;
                if (event.type === "stopped") {
                  m.stopped = true;
                } else if (status && (status < 200 || status >= 300)) throw replyHttp(status, payload);
                else if (event.type === "error") throw Object.assign(new Error(event.message), { kind: event.code === "no_backend" ? "no-backend" : "server" });
                m.outputs = normalizeOutputs(event.outputs);
                return;
              }
            }
          }
        } else if (res && res.status < 500) throw jammyHttp(res.status);
      } finally {
        clearTimeout(timer);
        reader?.cancel().catch(() => {});
      }
      if (connection.signal.aborted && (info.userStop || info.steer) && !cancelled) continue;
      await new Promise((resolve) => setTimeout(resolve, delay));
      delay = Math.min(delay * 2, 3000);
    }
  } finally {
    document.removeEventListener("visibilitychange", foreground);
    removeEventListener("online", wake);
    removeEventListener("pageshow", restored);
  }
}

function handleEvent(block, push, sink) {
  const [event, data] = block.split("\n", 2);
  if (!data?.startsWith("data: ")) return;
  switch (event) {
    case "event: text":
      push(JSON.parse(data.slice(6)).delta);
      break;
    case "event: reasoning":
      sink.think(JSON.parse(data.slice(6)).delta);
      break;
    case "event: tool.start": {
      const { id, tool, emoji, label, args } = JSON.parse(data.slice(6));
      sink.full(JSON.stringify({ id, tool, emoji, label, args }, null, 2));
      sink.step(`${emoji} ${tool}${label ? ": " + label : ""}`);
      push(`\n\`${emoji} ${tool}${label ? ": " + label : ""}\`\n`);
      break;
    }
    case "event: risk": {
      const { id, level, reason, source, ask, decision, suggestion } = JSON.parse(data.slice(6));
      // `decision`: allowed, blocked (Auto stopped it) or ask (it waits for an approval). Older workspaces send only `ask`.
      const decided = ["allowed", "blocked", "ask"].includes(decision) ? decision : ask === true ? "ask" : "allowed";
      if (level in { low: 1, medium: 1, high: 1 }) sink.risk(id, { level, reason: String(reason ?? "").slice(0, 300), source: ["rules", "model", "error"].includes(source) ? source : "model", ask: decided === "ask", decision: decided, suggestion: String(suggestion ?? "").slice(0, 300) });
      break;
    }
    case "event: approval": {
      const { id, tool, server, args, level, reason, label, unattended, expires, light } = JSON.parse(data.slice(6));
      // A scheduled job's request waits hours for an answer; the card says until when.
      const wait = { unattended: unattended === true, expires: Number.isFinite(expires) ? expires : 0 };
      // The privacy shield found a detail it doesn't know in the message: hide it or send it as is.
      if (tool === "privacy") sink.ask({ id, privacy: true, label: String(label ?? ""), kind: String(JSON.parse(data.slice(6)).kind ?? ""), reason: String(reason ?? ""), ...wait });
      else if (typeof tool === "string" && tool.startsWith("mcp_")) sink.ask({ id, tool, server: String(server ?? ""), label: String(label ?? tool), args: args && typeof args === "object" ? args : {}, level: level in { low: 1, medium: 1, high: 1 } ? level : null, reason: String(reason ?? ""), ...wait });
      // A script that would run with saved secrets: the card shows the script and offers to trust it for good.
      else if (tool === "run_with_secrets") sink.ask({ id, tool, script: String(args?.script ?? ""), secrets: Array.isArray(args?.secrets) ? args.secrets.map(String) : [], label: String(label ?? ""), reason: String(reason ?? "").slice(0, 200), light: light === "green" ? "green" : "amber", ...wait });
      // Memory and job tools ask too in a chat from Discord (see docs/tool-safety.md).
      else if (typeof tool === "string" && tool !== "shell") sink.ask({ id, tool, own: true, label: String(label ?? ""), args: args && typeof args === "object" ? args : {}, level: null, reason: String(reason ?? ""), ...wait });
      else sink.ask({ id, command: String(args?.command ?? label ?? ""), level, reason, ...wait });
      break;
    }
    case "event: route": {
      // The model the workspace's router picked for this chat (route null: the router failed and MODEL_NAME answers).
      // `change`: first (the chat's first reply), up (a later message moved it up) or stay (a later check kept it).
      const { route, model, error, effort, change, from, reason, said } = JSON.parse(data.slice(6));
      const text = (value, max) => (typeof value === "string" && value ? value.slice(0, max) : undefined);
      if (typeof model === "string" && model) {
        const routed = { model: model.slice(0, 200), route: text(route, 32) ?? null };
        const extra = { error: text(error, 300), effort: effort in { low: 1, medium: 1, high: 1 } ? effort : undefined, change: ["first", "up", "stay"].includes(change) ? change : undefined, from: text(from, 32), reason: text(reason, 200), said: text(said, 32) };
        for (const [key, value] of Object.entries(extra)) if (value !== undefined) routed[key] = value;
        sink.route(routed);
      }
      break;
    }
    case "event: effort": {
      // Jammy raised its own reasoning effort for the rest of the chat.
      const { from, to, reason } = JSON.parse(data.slice(6));
      if (to in { low: 1, medium: 1, high: 1 }) sink.raise({ from: from in { low: 1, medium: 1, high: 1 } ? from : null, to, reason: String(reason ?? "").slice(0, 200) });
      break;
    }
    case "event: model": {
      // The model (and effort) answering this reply, after any routing: shown as a label under the reply.
      const { model, effort } = JSON.parse(data.slice(6));
      if (typeof model === "string" && model) sink.by({ model: model.slice(0, 200), ...(effort in { low: 1, medium: 1, high: 1 } ? { effort } : {}) });
      break;
    }
    case "event: privacy": {
      // What the privacy shield hid in the message (placeholder labels only), and whether its detector failed.
      const { hidden, error } = JSON.parse(data.slice(6));
      const labels = Array.isArray(hidden) ? hidden.filter((l) => typeof l === "string").slice(0, 20).map((l) => l.slice(0, 48)) : [];
      // A detail newly hidden in this message: fetch the list again so it is highlighted in the chat.
      if (labels.length) refreshShield();
      sink.shield?.({ hidden: labels, ...(typeof error === "string" && error ? { error: error.slice(0, 300) } : {}) });
      break;
    }
    case "event: approval.resolved":
      sink.answered(JSON.parse(data.slice(6)).id);
      break;
    case "event: tool.end": {
      const { id, ok, output, truncated, job_id } = JSON.parse(data.slice(6));
      sink.end(id, { ok: ok !== false, text: typeof output === "string" ? output : "", cut: truncated === true });
      if (isPrivateKey(job_id)) sink.job(job_id);
      break;
    }
  }
}

export function explainError(err) {
  if (err.kind === "no-backend") return `<b>No backend is configured.</b> Set <code>WORKSPACE_URL</code> and <code>WORKSPACE_TOKEN</code> in <code>.env</code> and restart Jammy.`;
  if (err.kind === "http") return `<b>The backend returned ${err.status}.</b> ${esc(err.message || "")}`;
  if (err.kind === "network") return `<b>I can't reach the Jammy server.</b> Check that it is running and that this device is online.`;
  return `<b>Something went wrong.</b> ${esc(err.message || String(err))}`;
}
