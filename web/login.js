// Anmeldung, Ersteinrichtung und 2FA-Einrichtung.

import { $, api, renderTopbar, toast } from "./common.js";

const params = new URLSearchParams(location.search);
const next = (() => {
  const n = params.get("next");
  return n && n.startsWith("/") && !n.startsWith("//") ? n : "/book.html";
})();
let ticket = null;

function show(step) {
  for (const id of ["step-login", "step-totp", "step-setup", "step-codes"]) $(id).hidden = id !== step;
  const focus = { "step-totp": "totp-code", "step-setup": "enable-code" }[step];
  if (focus) setTimeout(() => $(focus).focus(), 0);
}

function showError(msg) {
  $("login-error").textContent = msg;
  $("login-error").hidden = !msg;
}

async function afterPassword(res) {
  ticket = res.ticket;
  if (res.next === "done") return void (location.href = next);
  if (res.next === "totp") return show("step-totp");
  if (res.next === "totp_setup") return startTotpSetup();
}

async function startTotpSetup() {
  const res = await api("/api/totp/setup", { method: "POST", body: { ticket } });
  ticket = res.ticket;
  $("qr").innerHTML = res.svg; // SVG vom eigenen Server
  $("totp-secret").textContent = res.secret.replace(/(.{4})/g, "$1 ").trim();
  show("step-setup");
}

const info = await renderTopbar("login");
if (params.get("error")) showError(params.get("error"));

if (info.user && !params.get("error")) {
  location.href = next;
} else if (info.setup_needed) {
  $("login-title").textContent = "Einrichtung";
  $("setup-form").hidden = false;
  $("setup-token").value = params.get("token") ?? "";
} else {
  $("login-form").hidden = !info.local_login;
  if (info.oidc) {
    $("oidc-box").hidden = false;
    $("oidc-divider").hidden = !info.local_login;
    $("oidc-button").textContent = info.oidc;
    $("oidc-button").href = `/auth/oidc/start?next=${encodeURIComponent(next)}`;
  }
  if (!info.local_login && !info.oidc) showError("Auf diesem Server ist keine Anmeldung eingerichtet.");
  setTimeout(() => $("username").focus(), 0);
}

$("login-form").addEventListener("submit", async (e) => {
  e.preventDefault();
  showError("");
  try {
    const res = await api("/api/login", { method: "POST", body: { username: $("username").value, password: $("password").value } });
    $("password").value = "";
    await afterPassword(res);
  } catch (err) {
    showError(err.message);
  }
});

$("setup-form").addEventListener("submit", async (e) => {
  e.preventDefault();
  showError("");
  if ($("setup-pass").value !== $("setup-pass2").value) return showError("Die Kennwörter stimmen nicht überein.");
  try {
    const res = await api("/api/setup", {
      method: "POST",
      body: { token: $("setup-token").value, username: $("setup-user").value, password: $("setup-pass").value },
    });
    await afterPassword(res);
  } catch (err) {
    showError(err.message);
  }
});

$("totp-form").addEventListener("submit", async (e) => {
  e.preventDefault();
  try {
    await api("/api/login/totp", { method: "POST", body: { ticket, code: $("totp-code").value } });
    location.href = next;
  } catch (err) {
    toast(err.message, "error");
    $("totp-code").select();
    if (err.status === 400) show("step-login");
  }
});

$("enable-form").addEventListener("submit", async (e) => {
  e.preventDefault();
  try {
    const res = await api("/api/totp/enable", { method: "POST", body: { ticket, code: $("enable-code").value } });
    $("codes").replaceChildren(...res.recovery_codes.map((c) => Object.assign(document.createElement("li"), { textContent: c })));
    show("step-codes");
  } catch (err) {
    toast(err.message, "error");
    $("enable-code").select();
  }
});

$("codes-done").onclick = () => { location.href = next; };
