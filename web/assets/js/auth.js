// Signing out, and going back to the sign-in page when a session ends while the page is open.
import { signOut } from "./config.js";
import { $ } from "./util.js";

const toLogin = () => location.assign("/login?next=" + encodeURIComponent(location.pathname + location.search) + location.hash);
const realFetch = window.fetch.bind(window);
window.fetch = async (...args) => {
  const response = await realFetch(...args);
  if (response.status === 401 && response.headers.get("X-Jammy-Login") === "required") toLogin();
  return response;
};

if (signOut) {
  $("signOutSettings").hidden = false;
  $("signOut").onclick = async () => {
    $("signOut").disabled = true;
    try { await realFetch("/api/logout", { method: "POST" }); } catch { /* the cookie is gone either way once the server answers */ }
    location.assign("/login");
  };
}
