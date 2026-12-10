// Verwaltung: Einstellungen, Benutzer, Geräte, Protokoll.

import { $, api, el, formatId, formatTime, renderTopbar, requireLogin, toast } from "./common.js";

await renderTopbar("admin");
const info = await requireLogin(true);

// ---------------------------------------------------------------- Reiter

const loaders = { settings: loadSettings, users: loadUsers, devices: loadDevices, audit: loadAudit };
function openTab(name) {
  for (const b of document.querySelectorAll(".tab")) b.classList.toggle("active", b.dataset.tab === name);
  for (const k of Object.keys(loaders)) $(`tab-${k}`).hidden = k !== name;
  history.replaceState(null, "", `#${name}`);
  loaders[name]().catch((e) => toast(e.message, "error"));
}
for (const b of document.querySelectorAll(".tab")) b.onclick = () => openTab(b.dataset.tab);

// ---------------------------------------------------------------- Einstellungen

const SOURCE = { database: "hier gesetzt", env: ".env", default: "Standard" };

function settingInput(s) {
  if (s.kind === "bool") {
    const i = el("input", { type: "checkbox" });
    i.checked = s.value === "true";
    return [i, () => i.checked];
  }
  if (s.kind === "list") {
    const t = el("textarea", { rows: 3, placeholder: "stun:stun.example.org:3478" });
    t.value = s.value;
    return [t, () => t.value];
  }
  const i = el("input", {
    type: s.kind === "secret" ? "password" : s.kind === "number" ? "number" : "text",
    autocomplete: "off",
    placeholder: s.kind === "secret" ? (s.is_set ? "•••••• (gesetzt – leer lassen zum Behalten)" : "nicht gesetzt") : "",
  });
  if (s.kind !== "secret") i.value = s.value;
  return [i, () => i.value];
}

async function loadSettings() {
  const res = await api("/api/admin/settings");
  const box = $("settings");
  box.replaceChildren();
  let group = null;
  for (const s of res.settings) {
    if (s.group !== group) {
      group = s.group;
      box.append(el("h3", { text: group }));
    }
    const [input, read] = settingInput(s);
    const save = el("button", { type: "button", text: "Speichern" });
    const reset = el("button", { type: "button", class: "ghost", text: "Zurücksetzen", disabled: s.source !== "database" });
    save.onclick = async () => {
      const value = read();
      if (s.kind === "secret" && value === "") return toast("Leer – nichts geändert");
      try {
        await api(`/api/admin/settings/${s.key}`, { method: "PUT", body: { value } });
        toast(`${s.label} gespeichert`, "ok");
        loadSettings();
      } catch (e) {
        toast(e.message, "error");
      }
    };
    reset.onclick = async () => {
      await api(`/api/admin/settings/${s.key}`, { method: "DELETE" });
      toast(`${s.label} zurückgesetzt`, "ok");
      loadSettings();
    };
    const fallback = s.kind === "secret" ? "" : ` · ohne Änderung: ${s.fallback === "" ? "leer" : s.fallback.replace(/\n/g, ", ")}`;
    const meta = el("div", { class: "setting-meta" },
      el("span", { class: `badge src-${s.source}`, text: SOURCE[s.source] }),
      el("code", { text: s.env }),
      el("span", { text: fallback }));
    const row = el("div", { class: `setting kind-${s.kind}` },
      el("div", { class: "setting-label" }, el("strong", { text: s.label }), s.help ? el("div", { class: "hint", text: s.help }) : null, meta),
      el("div", { class: "setting-input" }, input, el("div", { class: "actions" }, save, reset)));
    if (s.key === "oidc_issuer") {
      row.querySelector(".setting-label").append(el("div", { class: "hint" }, "Redirect-URI für den Provider: ", el("code", { text: res.redirect_uri })));
    }
    box.append(row);
  }
  const st = res.startup;
  $("startup").replaceChildren(
    ...[
      ["Lauscht auf", `${st.listen}${st.tls ? " (TLS)" : ""}`],
      ["Datenverzeichnis", st.data_dir],
      ["Web-Verzeichnis", st.web_dir],
      [".env-Datei", st.env_file ?? "keine geladen"],
    ].flatMap(([k, v]) => [el("dt", { text: k }), el("dd", { text: v })]),
  );
}

// ---------------------------------------------------------------- Benutzer

async function loadUsers() {
  const { users } = await api("/api/admin/users");
  const t = $("users");
  t.replaceChildren(el("tr", {}, ["Benutzer", "Name / E-Mail", "Rolle", "2FA", "Letzte Anmeldung", ""].map((h) => el("th", { text: h }))));
  for (const u of users) {
    const self = u.id === info.user.id;
    const act = async (body, msg) => {
      try {
        await api(`/api/admin/users/${u.id}`, { method: "PUT", body });
        toast(msg, "ok");
        loadUsers();
      } catch (e) {
        toast(e.message, "error");
      }
    };
    const buttons = [
      el("button", { class: "ghost", type: "button", text: u.is_admin ? "Admin entziehen" : "Zum Admin", disabled: self,
        onclick: () => act({ is_admin: !u.is_admin }, "Rolle geändert") }),
      el("button", { class: "ghost", type: "button", text: u.disabled ? "Entsperren" : "Sperren", disabled: self,
        onclick: () => act({ disabled: !u.disabled }, u.disabled ? "Entsperrt" : "Gesperrt") }),
      u.totp_enabled ? el("button", { class: "ghost", type: "button", text: "2FA zurücksetzen",
        onclick: () => confirm(`2FA von ${u.username} zurücksetzen?`) && act({ reset_totp: true }, "2FA zurückgesetzt") }) : null,
      u.oidc ? null : el("button", { class: "ghost", type: "button", text: "Kennwort",
        onclick: () => {
          const pw = prompt(`Neues Kennwort für ${u.username} (mind. 10 Zeichen):`);
          if (pw) act({ password: pw }, "Kennwort gesetzt");
        } }),
      el("button", { class: "ghost danger-text", type: "button", text: "Löschen", disabled: self,
        onclick: async () => {
          if (!confirm(`Benutzer ${u.username} endgültig löschen?`)) return;
          await api(`/api/admin/users/${u.id}`, { method: "DELETE" });
          loadUsers();
        } }),
    ];
    t.append(el("tr", { class: u.disabled ? "disabled" : "" },
      el("td", {}, el("strong", { text: u.username }), u.oidc ? el("span", { class: "badge", text: "SSO" }) : null),
      el("td", { text: [u.display_name, u.email].filter(Boolean).join(" · ") || "–" }),
      el("td", { text: `${u.is_admin ? "Admin" : "Benutzer"}${u.disabled ? " (gesperrt)" : ""}` }),
      el("td", { text: u.totp_enabled ? "aktiv" : u.oidc ? "über SSO" : "–" }),
      el("td", { text: formatTime(u.last_login) }),
      el("td", { class: "row-actions" }, buttons)));
  }
}

$("user-form").addEventListener("submit", async (e) => {
  e.preventDefault();
  try {
    await api("/api/admin/users", {
      method: "POST",
      body: {
        username: $("u-name").value,
        display_name: $("u-display").value,
        email: $("u-email").value,
        password: $("u-pass").value,
        is_admin: $("u-admin").checked,
      },
    });
    $("user-form").reset();
    toast("Benutzer angelegt", "ok");
    loadUsers();
  } catch (err) {
    toast(err.message, "error");
  }
});

// ---------------------------------------------------------------- Geräte

async function loadDevices() {
  const { devices } = await api("/api/admin/devices");
  const t = $("devices");
  t.replaceChildren(el("tr", {}, ["", "Gerät", "ID", "System", "Besitzer", "Zuerst / zuletzt gesehen", ""].map((h) => el("th", { text: h }))));
  if (!devices.length) t.append(el("tr", {}, el("td", { colspan: 7, class: "muted", text: "Noch keine Geräte verbunden." })));
  for (const { device: d, online } of devices) {
    const owner = el("input", { value: d.owner ?? "", placeholder: "Benutzername", size: 12 });
    const setOwner = el("button", { class: "ghost", type: "button", text: "Zuordnen", onclick: async () => {
      try {
        await api(`/api/admin/devices/${d.device_id}`, { method: "PUT", body: { owner: owner.value } });
        toast("Besitzer geändert", "ok");
        loadDevices();
      } catch (e) {
        toast(e.message, "error");
      }
    } });
    const forget = el("button", { class: "ghost danger-text", type: "button", text: "Vergessen", onclick: async () => {
      if (!confirm(`Gerät ${formatId(d.device_id)} vergessen? Der nächste Agent mit dieser ID wird neu angelernt.`)) return;
      await api(`/api/admin/devices/${d.device_id}`, { method: "DELETE" });
      loadDevices();
    } });
    t.append(el("tr", {},
      el("td", {}, el("span", { class: `dot ${online ? "on" : ""}`, title: online ? "online" : "offline" })),
      el("td", {}, el("strong", { text: d.hostname })),
      el("td", {}, el("a", { href: `/?connect=${d.device_id}`, text: formatId(d.device_id) })),
      el("td", { text: `${d.os} · v${d.agent_version}` }),
      el("td", { class: "row-actions" }, owner, setOwner),
      el("td", { text: `${formatTime(d.first_seen)} / ${formatTime(d.last_seen)}` }),
      el("td", {}, forget)));
  }
}

// ---------------------------------------------------------------- Protokoll

const EVENTS = {
  login: "Anmeldung", login_failed: "Anmeldung fehlgeschlagen", setup: "Einrichtung", totp_enabled: "2FA eingerichtet",
  password_changed: "Kennwort geändert", session_start: "Sitzung gestartet", setting_changed: "Einstellung geändert",
  setting_reset: "Einstellung zurückgesetzt", user_created: "Benutzer angelegt", user_changed: "Benutzer geändert",
  user_deleted: "Benutzer gelöscht", device_owner: "Gerätebesitzer geändert", device_forgotten: "Gerät vergessen",
  device_claimed: "Gerät zugeordnet", device_key_mismatch: "Fremder Geräteschlüssel", client_linked: "Client angemeldet",
};

async function loadAudit() {
  const { entries } = await api("/api/admin/audit?limit=300");
  const t = $("audit");
  t.replaceChildren(el("tr", {}, ["Zeit", "Ereignis", "Benutzer", "Gerät", "IP", "Details"].map((h) => el("th", { text: h }))));
  for (const a of entries) {
    t.append(el("tr", { class: a.event.includes("fail") || a.event.includes("mismatch") ? "warn" : "" },
      el("td", { text: formatTime(a.ts) }),
      el("td", { text: EVENTS[a.event] ?? a.event }),
      el("td", { text: a.username || "–" }),
      el("td", { text: a.device_id ? formatId(a.device_id) : "–" }),
      el("td", { text: a.ip || "–" }),
      el("td", { text: a.detail })));
  }
}
$("audit-reload").onclick = loadAudit;

openTab(location.hash.slice(1) in loaders ? location.hash.slice(1) : "settings");
