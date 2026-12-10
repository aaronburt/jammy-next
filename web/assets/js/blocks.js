// Rich fenced blocks in replies: ```chart (JSON drawn as SVG) and ```mermaid (diagrams, loaded on first use).

const SVG = "http://www.w3.org/2000/svg";
const svg = (tag, attrs = {}, parent) => {
  const el = document.createElementNS(SVG, tag);
  for (const [k, v] of Object.entries(attrs)) el.setAttribute(k, v);
  if (parent) parent.appendChild(el);
  return el;
};
const isDark = () => {
  const theme = document.documentElement.dataset.theme;
  return theme ? theme === "dark" : matchMedia("(prefers-color-scheme: dark)").matches;
};

// A figure holds the drawing, an optional table view, and the source as an ordinary code block.
function figure(kind, source, lang) {
  const fig = document.createElement("figure"); fig.className = "rich " + kind;
  fig.innerHTML = `<div class="rich-body"></div><div class="rich-bar"><button type="button" class="src-toggle" aria-expanded="false">Show source</button></div><pre hidden><code></code></pre>`;
  const pre = fig.querySelector("pre"), code = pre.firstChild;
  code.className = "language-" + lang; code.textContent = source;
  const toggle = fig.querySelector(".src-toggle");
  toggle.onclick = () => {
    const wrap = pre.closest(".codeblock") || pre;
    const open = wrap.hidden; wrap.hidden = !open;
    toggle.setAttribute("aria-expanded", String(open)); toggle.textContent = open ? "Hide source" : "Show source";
  };
  return fig;
}
function fail(fig, message) {
  const note = document.createElement("p"); note.className = "rich-error"; note.textContent = message;
  fig.querySelector(".rich-body").replaceChildren(note);
  const pre = fig.querySelector("pre"); pre.hidden = false;
  const wrap = pre.closest(".codeblock"); if (wrap) wrap.hidden = false;
  fig.querySelector(".src-toggle")?.remove();
}

// ---------- charts ----------
const CHART_TYPES = new Set(["bar", "hbar", "line"]);
export function parseChart(text) {
  let spec;
  try { spec = JSON.parse(text); } catch { throw new Error("The chart data isn't valid JSON."); }
  if (!spec || typeof spec !== "object") throw new Error("The chart data isn't a JSON object.");
  const type = CHART_TYPES.has(spec.type) ? spec.type : "bar";
  const labels = Array.isArray(spec.labels) ? spec.labels.map((l) => String(l)).slice(0, 60) : [];
  let series = Array.isArray(spec.series) ? spec.series : Array.isArray(spec.values) ? [{ name: "", values: spec.values }] : [];
  series = series.slice(0, 6).map((s, i) => ({
    name: typeof s?.name === "string" ? s.name : series.length > 1 ? "Series " + (i + 1) : "",
    values: (Array.isArray(s?.values) ? s.values : []).slice(0, labels.length).map((v) => (typeof v === "number" && Number.isFinite(v) ? v : null)),
  }));
  if (!labels.length || !series.length || !series.some((s) => s.values.some((v) => v !== null))) throw new Error("The chart needs labels and at least one series of numbers.");
  const text_ = (v, max) => (typeof v === "string" ? v.slice(0, max) : "");
  return { type, labels, series, title: text_(spec.title, 120), unit: text_(spec.unit, 12), caption: text_(spec.caption, 240) };
}

function niceTicks(min, max, count = 4) {
  if (min === max) { max = min + 1; }
  const span = max - min, step0 = span / count, mag = 10 ** Math.floor(Math.log10(step0));
  const step = [1, 2, 2.5, 5, 10].map((m) => m * mag).find((s) => s >= step0);
  const lo = Math.floor(min / step) * step, hi = Math.ceil(max / step) * step;
  const ticks = [];
  for (let v = lo; v <= hi + step / 2; v += step) ticks.push(+v.toFixed(10));
  return ticks;
}
const fmt = (v, unit) => {
  const abs = Math.abs(v);
  const n = abs >= 1e9 ? (v / 1e9).toFixed(1).replace(/\.0$/, "") + "B" : abs >= 1e6 ? (v / 1e6).toFixed(1).replace(/\.0$/, "") + "M" : abs >= 1e4 ? (v / 1e3).toFixed(1).replace(/\.0$/, "") + "k" : String(+v.toFixed(2));
  return /^[£$€¥]$/.test(unit) ? unit + n : unit === "%" ? n + "%" : unit ? n + " " + unit : n;
};
const fmtFull = (v, unit) => (v === null ? "no data" : /^[£$€¥]$/.test(unit) ? unit + v.toLocaleString() : unit === "%" ? v.toLocaleString() + "%" : v.toLocaleString() + (unit ? " " + unit : ""));
function tip(el, text) { const t = document.createElementNS(SVG, "title"); t.textContent = text; el.appendChild(t); }
// A bar whose data end is rounded and whose base sits square on the baseline.
function barPath(x, y, w, h, horizontal) {
  const r = Math.min(4, (horizontal ? h : w) / 2, Math.abs(horizontal ? w : h));
  if (horizontal) return `M${x},${y}h${w - r}a${r},${r} 0 0 1 ${r},${r}v${h - 2 * r}a${r},${r} 0 0 1 ${-r},${r}h${-(w - r)}z`;
  return `M${x},${y + h}v${-(h - r)}a${r},${r} 0 0 1 ${r},${-r}h${w - 2 * r}a${r},${r} 0 0 1 ${r},${r}v${h - r}z`;
}

export function drawChart(spec) {
  const { type, labels, series, unit } = spec;
  const values = series.flatMap((s) => s.values).filter((v) => v !== null);
  // Bars start at zero. A line may start nearer its data, unless that is close to zero anyway.
  let min = Math.min(...values), max = Math.max(...values);
  if (type !== "line" || (min >= 0 && min < max * 0.35) || (max <= 0 && max > min * 0.35)) { min = Math.min(0, min); max = Math.max(0, max); }
  const ticks = niceTicks(min, max);
  const lo = ticks[0], hi = ticks.at(-1);
  const horizontal = type === "hbar";
  const W = 640, labelW = horizontal ? Math.min(180, 12 + 7 * Math.max(...labels.map((l) => l.length))) : 0;
  const rowH = 26, H = horizontal ? Math.max(120, 30 + labels.length * (rowH * Math.max(1, series.length * 0.6))) : 260;
  const pad = { t: 12, r: 16, b: horizontal ? 24 : 34, l: horizontal ? labelW : 12 + 7 * Math.max(...ticks.map((t) => fmt(t, unit).length)) };
  const pw = W - pad.l - pad.r, ph = H - pad.t - pad.b;
  const root = svg("svg", { viewBox: `0 0 ${W} ${Math.round(H)}`, role: "img", class: "chart-svg" });
  if (spec.title) tip(root, spec.title);
  const scale = (v) => (v - lo) / (hi - lo || 1);
  const grid = svg("g", { class: "grid" }, root);
  ticks.forEach((t) => {
    if (horizontal) {
      const x = pad.l + scale(t) * pw;
      svg("line", { x1: x, x2: x, y1: pad.t, y2: pad.t + ph, class: t === 0 ? "zero" : "" }, grid);
      svg("text", { x, y: H - 6, "text-anchor": "middle" }, grid).textContent = fmt(t, unit);
    } else {
      const y = pad.t + ph - scale(t) * ph;
      svg("line", { x1: pad.l, x2: pad.l + pw, y1: y, y2: y, class: t === 0 ? "zero" : "" }, grid);
      svg("text", { x: pad.l - 8, y: y + 4, "text-anchor": "end" }, grid).textContent = fmt(t, unit);
    }
  });
  const n = labels.length, band = (horizontal ? ph : pw) / n;
  const every = horizontal ? 1 : Math.ceil(n / Math.max(1, Math.floor(pw / 64)));
  const axis = svg("g", { class: "axis" }, root);
  labels.forEach((label, i) => {
    if (i % every) return;
    const short = label.length > 22 ? label.slice(0, 21) + "…" : label;
    const el = horizontal
      ? svg("text", { x: pad.l - 8, y: pad.t + band * (i + 0.5) + 4, "text-anchor": "end" }, axis)
      : svg("text", { x: pad.l + (type === "line" ? (n > 1 ? (i / (n - 1)) * pw : pw / 2) : band * (i + 0.5)), y: H - 12, "text-anchor": "middle" }, axis);
    el.textContent = short;
    if (short !== label) tip(el, label);
  });
  const marks = svg("g", { class: "marks" }, root);
  const zero = scale(Math.max(lo, Math.min(0, hi)));
  if (type === "line") {
    const xAt = (i) => pad.l + (n > 1 ? (i / (n - 1)) * pw : pw / 2);
    const yAt = (v) => pad.t + ph - scale(v) * ph;
    series.forEach((s, si) => {
      const g = svg("g", { class: "s" + (si + 1) }, marks);
      let d = "", pen = false;
      s.values.forEach((v, i) => { if (v === null) { pen = false; return; } d += (pen ? "L" : "M") + xAt(i).toFixed(1) + "," + yAt(v).toFixed(1); pen = true; });
      svg("path", { d, class: "line" }, g);
      s.values.forEach((v, i) => {
        if (v === null) return;
        const hit = svg("circle", { cx: xAt(i), cy: yAt(v), r: n <= 24 ? 4 : 2.5, class: "dot" }, g);
        tip(hit, `${s.name ? s.name + ", " : ""}${labels[i]}: ${fmtFull(v, unit)}`);
      });
    });
  } else {
    const k = series.length, inner = band * (k > 1 ? 0.8 : 0.62), gap = k > 1 ? 2 : 0, size = (inner - gap * (k - 1)) / k;
    series.forEach((s, si) => {
      const g = svg("g", { class: "s" + (si + 1) }, marks);
      s.values.forEach((v, i) => {
        if (v === null) return;
        const at = (horizontal ? pad.t : pad.l) + band * i + (band - inner) / 2 + si * (size + gap);
        const from = zero, to = scale(v), lenFrac = Math.abs(to - from);
        let path;
        if (horizontal) {
          const x0 = pad.l + Math.min(from, to) * pw, w = Math.max(1, lenFrac * pw);
          path = v >= 0 ? barPath(x0, at, w, size, true) : `M${x0},${at}h${w}v${size}h${-w}z`;
        } else {
          const h = Math.max(1, lenFrac * ph), y0 = pad.t + ph - Math.max(from, to) * ph;
          path = v >= 0 ? barPath(at, y0, size, h, false) : `M${at},${y0}h${size}v${h}h${-size}z`;
        }
        const bar = svg("path", { d: path, class: "bar" }, g);
        tip(bar, `${s.name ? s.name + ", " : ""}${labels[i]}: ${fmtFull(v, unit)}`);
      });
    });
  }
  return root;
}

function chartTable(spec) {
  const table = document.createElement("table");
  const head = table.createTHead().insertRow();
  [" ", ...spec.series.map((s) => s.name || "Value")].forEach((t) => { const th = document.createElement("th"); th.textContent = t; head.appendChild(th); });
  const body = table.createTBody();
  spec.labels.forEach((label, i) => {
    const row = body.insertRow();
    row.insertCell().textContent = label;
    spec.series.forEach((s) => { row.insertCell().textContent = fmtFull(s.values[i] ?? null, spec.unit); });
  });
  const wrap = document.createElement("div"); wrap.className = "tbl"; wrap.appendChild(table);
  return wrap;
}

function chartFigure(source) {
  const fig = figure("chart", source, "json");
  let spec;
  try { spec = parseChart(source); } catch (err) { fail(fig, err.message); return fig; }
  const body = fig.querySelector(".rich-body");
  if (spec.title) { const h = document.createElement("figcaption"); h.textContent = spec.title; fig.prepend(h); }
  if (spec.series.length > 1) {
    const legend = document.createElement("div"); legend.className = "legend";
    spec.series.forEach((s, i) => { const item = document.createElement("span"); item.className = "s" + (i + 1); item.innerHTML = "<i></i>"; item.append(s.name); legend.appendChild(item); });
    body.appendChild(legend);
  }
  body.appendChild(drawChart(spec));
  if (spec.caption) { const c = document.createElement("p"); c.className = "rich-caption"; c.textContent = spec.caption; body.appendChild(c); }
  const table = chartTable(spec); table.hidden = true; body.appendChild(table);
  const view = document.createElement("button"); view.type = "button"; view.className = "view-toggle"; view.textContent = "Show as table"; view.setAttribute("aria-expanded", "false");
  view.onclick = () => { const open = table.hidden; table.hidden = !open; body.querySelector("svg").toggleAttribute("hidden", open); view.textContent = open ? "Show as chart" : "Show as table"; view.setAttribute("aria-expanded", String(open)); };
  fig.querySelector(".rich-bar").prepend(view);
  return fig;
}

// ---------- mermaid ----------
let mermaid;
const diagramCache = new Map();
function loadMermaid() {
  mermaid ||= import("/assets/vendor/mermaid/mermaid.esm.min.mjs").then((m) => m.default);
  return mermaid;
}
// Mermaid's colours come from the page's own theme. It only understands sRGB, so each CSS colour is read back
// through a 1x1 canvas.
function cssColor(name) {
  const probe = document.createElement("canvas").getContext("2d", { willReadFrequently: true });
  probe.fillStyle = getComputedStyle(document.documentElement).getPropertyValue(name).trim() || "#888";
  probe.fillRect(0, 0, 1, 1);
  const [r, g, b] = probe.getImageData(0, 0, 1, 1).data;
  return "#" + [r, g, b].map((v) => v.toString(16).padStart(2, "0")).join("");
}
function mermaidTheme() {
  const dark = isDark(), bg = cssColor("--surface"), fg = cssColor("--fg"), accent = cssColor("--accent"), muted = cssColor("--muted"), panel = cssColor("--panel");
  return {
    startOnLoad: false, securityLevel: "strict", theme: "base", fontFamily: getComputedStyle(document.body).fontFamily,
    flowchart: { nodeSpacing: 28, rankSpacing: 36, padding: 10 },
    themeVariables: {
      darkMode: dark, background: bg, fontSize: "16px",
      primaryColor: panel, primaryTextColor: fg, primaryBorderColor: accent, lineColor: muted, textColor: fg,
      secondaryColor: bg, tertiaryColor: bg, noteBkgColor: panel, noteTextColor: fg, noteBorderColor: muted,
      actorBkg: panel, actorBorder: accent, actorTextColor: fg, signalColor: fg, signalTextColor: fg,
    },
  };
}
// The SVG Mermaid returns carries a <style> element and style attributes, which the page's CSP would block if it
// were inserted as markup. Its rules go into a constructed stylesheet inside a shadow root instead, and each style
// attribute is set through the CSSOM.
function adopt(svgText, host) {
  const doc = new DOMParser().parseFromString(svgText, "image/svg+xml");
  const root = doc.documentElement;
  if (root.nodeName !== "svg") throw new Error("Mermaid returned no drawing.");
  const css = [...root.querySelectorAll("style")].map((s) => { const t = s.textContent; s.remove(); return t; }).join("\n");
  const all = [root, ...root.querySelectorAll("*")];
  const styles = all.map((el) => { const v = el.getAttribute("style"); if (v !== null) el.removeAttribute("style"); return v; });
  root.querySelectorAll("script, foreignObject iframe, [onload], [onclick]").forEach((el) => el.remove());
  const node = document.importNode(root, true);
  [node, ...node.querySelectorAll("*")].forEach((el, i) => { if (styles[i]) el.style.cssText = styles[i]; });
  node.removeAttribute("height"); node.style.maxWidth = node.style.maxWidth || "100%";
  const shadow = host.shadowRoot || host.attachShadow({ mode: "open" });
  const sheet = new CSSStyleSheet();
  sheet.replaceSync(css + "\n:host { display: block; } svg { display: block; margin: 0 auto; height: auto; max-width: 100%; }");
  shadow.adoptedStyleSheets = [sheet];
  shadow.replaceChildren(node);
}
// Mermaid sizes boxes by measuring labels in a scratch copy of the drawing, whose <style> the CSP blocks, so the
// labels would be measured unstyled and clipped once styled. Its rules are scoped to the drawing's id, so the page
// keeps the last drawing's rules in a constructed stylesheet under a fixed id, and draws again when they change.
const MERMAID_ID = "jmermaid";
let measureSheet, measuredCss = "";
const styleOf = (svgText) => [...svgText.matchAll(/<style>([\s\S]*?)<\/style>/g)].map((m) => m[1]).join("\n");
async function measuredRender(mm, source) {
  if (!measureSheet) { measureSheet = new CSSStyleSheet(); document.adoptedStyleSheets = [...document.adoptedStyleSheets, measureSheet]; }
  let { svg: out } = await mm.render(MERMAID_ID, source);
  const css = styleOf(out);
  if (css && css !== measuredCss) {
    measureSheet.replaceSync(css); measuredCss = css;
    ({ svg: out } = await mm.render(MERMAID_ID, source));
  }
  return out;
}
let queue = Promise.resolve();
function mermaidFigure(source) {
  const fig = figure("diagram", source, "mermaid");
  const body = fig.querySelector(".rich-body");
  const host = document.createElement("div"); host.className = "mermaid-host";
  body.appendChild(host);
  const key = (isDark() ? "d:" : "l:") + source;
  const done = (svgText) => { try { adopt(svgText, host); } catch (err) { fail(fig, "This diagram couldn't be drawn: " + err.message); } };
  if (diagramCache.has(key)) { done(diagramCache.get(key)); return fig; }
  host.classList.add("loading"); host.textContent = "Drawing diagram…";
  // Mermaid keeps global state, so renders run one at a time.
  queue = queue.then(async () => {
    try {
      const mm = await loadMermaid();
      mm.initialize(mermaidTheme());
      const out = await measuredRender(mm, source);
      diagramCache.set(key, out);
      host.classList.remove("loading"); host.textContent = "";
      done(out);
    } catch (err) {
      document.querySelectorAll("body > #d" + MERMAID_ID + ", body > #" + MERMAID_ID).forEach((el) => el.remove());
      fail(fig, "This diagram couldn't be drawn: " + String(err?.message || err).split("\n")[0].slice(0, 200));
    }
  });
  return fig;
}

// Replace finished ```chart and ```mermaid blocks in a rendered reply with drawings.
export function richBlocks(el) {
  el.querySelectorAll("pre > code.language-chart, pre > code.language-mermaid").forEach((code) => {
    const pre = code.parentElement, source = code.textContent;
    pre.replaceWith(code.classList.contains("language-chart") ? chartFigure(source) : mermaidFigure(source));
  });
}
