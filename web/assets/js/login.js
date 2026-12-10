// The sign-in page. It runs on its own, so it imports only what it needs and keeps the theme and flavour the main page
// saved in this browser.
import { jam } from "./config.js";

const $ = (id) => document.getElementById(id);
const config = JSON.parse($("jammy-config")?.textContent || "{}");
const saved = (key, fallback) => { try { return JSON.parse(localStorage.getItem("jammy:" + key)) ?? fallback; } catch { return fallback; } };
const theme = saved("theme", "system"), flavour = saved("settings", {}).flavour;
if (theme === "light" || theme === "dark") document.documentElement.dataset.theme = theme;
if (flavour) document.documentElement.dataset.flavour = flavour;

const jar = $("loginJar");
jar.innerHTML = jam();
const face = jar.querySelector(".jam");
const mood = (name) => { face.classList.remove("think", "err", "shy"); if (name) face.classList.add(name); };

// Where to go after signing in: a path on this site only, plus any #handoff or #chat link the browser kept.
function destination() {
  const next = new URLSearchParams(location.search).get("next") || "/";
  const path = next.startsWith("/") && !next.startsWith("//") && !next.startsWith("/\\") ? next : "/";
  return path + location.hash;
}

if (config.password) {
  const form = $("loginForm"), input = $("password"), error = $("loginError"), button = $("signIn");
  form.hidden = false;
  input.focus();
  const shy = () => { if (!face.classList.contains("think")) mood(input.value ? "shy" : ""); };
  input.addEventListener("input", () => { error.hidden = true; input.removeAttribute("aria-invalid"); shy(); });
  form.addEventListener("submit", async (event) => {
    event.preventDefault();
    if (!input.value) return;
    button.disabled = true; mood("think");
    let message = "";
    try {
      const response = await fetch("/api/login", { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ password: input.value }) });
      if (response.ok) { location.replace(destination()); return; }
      message = (await response.json().catch(() => ({}))).error || `Sign-in failed (HTTP ${response.status}).`;
    } catch {
      message = "I can't reach the Jammy server.";
    }
    button.disabled = false; mood("err");
    error.textContent = message; error.hidden = false;
    input.setAttribute("aria-invalid", "true");
    input.select();
  });
} else if (config.proxy) {
  $("loginProxy").hidden = false; mood("err");
} else {
  $("loginSetup").hidden = false; mood("shy");
}
