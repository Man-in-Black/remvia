// Adressbuch und Konto.

import { $, api, el, formatId, formatTime, renderTopbar, requireLogin, toast } from "./common.js";

await renderTopbar("book");
const info = await requireLogin();
let entries = [];

const OS = { linux: "Linux", windows: "Windows", macos: "macOS", android: "Android", other: "Sonstiges" };

function connectUrl(id) {
  return `/?connect=${encodeURIComponent(id)}`;
}

function deviceRow({ title, id, meta, online, tags = [], actions = [] }) {
  const dot = el("span", { class: `dot ${online ? "on" : ""}`, title: online ? "online" : "offline" });
  const name = el("div", { class: "device-name" }, dot, title);
  const metaEl = el("div", { class: "device-meta", text: [formatId(id), ...meta].filter(Boolean).join(" · ") });
  const tagEl = tags.length ? el("div", { class: "tags" }, tags.map((t) => el("span", { class: "tag", text: t }))) : null;
  const connect = el("a", { class: `button ${online ? "" : "secondary"}`, href: connectUrl(id), text: "Verbinden" });
  return el("li", {}, el("div", { class: "grow" }, name, metaEl, tagEl), el("div", { class: "row-actions" }, ...actions, connect));
}

function render() {
  const q = $("filter").value.trim().toLowerCase();
  const list = entries.filter((e) => {
    if (!q) return true;
    const hay = [e.alias, e.hostname, e.device_id, e.note, ...e.tags].join(" ").toLowerCase();
    return hay.includes(q.replace(/\s/g, "")) || hay.includes(q);
  });
  $("book").replaceChildren();
  if (!list.length) {
    $("book").append(el("li", { class: "empty", text: entries.length ? "Keine Treffer" : "Noch keine Einträge – unten ein Gerät hinzufügen." }));
  }
  for (const e of list) {
    const edit = el("button", { class: "ghost", type: "button", text: "Bearbeiten", onclick: () => startEdit(e) });
    const del = el("button", {
      class: "ghost",
      type: "button",
      text: "Entfernen",
      onclick: async () => {
        if (!confirm(`„${e.alias || e.hostname || formatId(e.device_id)}“ aus dem Adressbuch entfernen?`)) return;
        await api(`/api/book/${e.id}`, { method: "DELETE" });
        load();
      },
    });
    $("book").append(deviceRow({
      title: e.alias || e.hostname || "Unbekanntes Gerät",
      id: e.device_id,
      meta: [e.alias && e.hostname ? e.hostname : null, OS[e.os] ?? null, e.note || null, e.online ? null : `zuletzt ${formatTime(e.last_seen)}`],
      online: e.online,
      tags: e.tags,
      actions: [edit, del],
    }));
  }
}

async function load() {
  const res = await api("/api/book");
  entries = res.entries;
  render();
  $("owned-card").hidden = !res.owned.length;
  $("owned").replaceChildren(
    ...res.owned.map(({ device: d, online }) =>
      deviceRow({ title: d.hostname, id: d.device_id, meta: [OS[d.os] ?? null, `v${d.agent_version}`], online })),
  );
}

function startEdit(e) {
  $("edit-id").value = e.id;
  $("b-device").value = formatId(e.device_id);
  $("b-device").disabled = true;
  $("b-alias").value = e.alias;
  $("b-tags").value = e.tags.join(", ");
  $("b-note").value = e.note;
  $("edit-title").textContent = "Eintrag bearbeiten";
  $("b-cancel").hidden = false;
  $("b-alias").focus();
}

function resetForm() {
  $("book-form").reset();
  $("edit-id").value = "";
  $("b-device").disabled = false;
  $("edit-title").textContent = "Gerät hinzufügen";
  $("b-cancel").hidden = true;
}

$("book-form").addEventListener("submit", async (ev) => {
  ev.preventDefault();
  const body = {
    device_id: $("b-device").value.replace(/\D/g, ""),
    alias: $("b-alias").value,
    tags: $("b-tags").value.split(","),
    note: $("b-note").value,
  };
  try {
    const id = $("edit-id").value;
    await api(id ? `/api/book/${id}` : "/api/book", { method: id ? "PUT" : "POST", body });
    resetForm();
    load();
  } catch (err) {
    toast(err.message, "error");
  }
});
$("b-cancel").onclick = resetForm;
$("filter").addEventListener("input", render);

// ---------------------------------------------------------------- Konto

const u = info.user;
$("account").replaceChildren(
  el("p", {}, `Angemeldet als `, el("strong", { text: u.display_name || u.username }),
    u.email ? ` (${u.email})` : "", u.is_admin ? " · Administrator" : "",
    u.oidc ? " · Anmeldung über SSO" : "", u.totp_enabled ? " · 2FA aktiv" : ""),
);
const local = !u.oidc;
$("pw-form").hidden = !local;
$("totp-actions").hidden = !local;
if (local && !u.totp_enabled) $("totp-renew").textContent = "Zwei-Faktor-Anmeldung einrichten";

$("pw-form").addEventListener("submit", async (ev) => {
  ev.preventDefault();
  try {
    await api("/api/me/password", { method: "POST", body: { current: $("pw-old").value, new: $("pw-new").value } });
    $("pw-form").reset();
    toast("Kennwort geändert", "ok");
  } catch (err) {
    toast(err.message, "error");
  }
});

let ticket = null;
$("totp-renew").onclick = async () => {
  const res = await api("/api/totp/setup", { method: "POST", body: {} });
  ticket = res.ticket;
  $("qr").innerHTML = res.svg;
  $("totp-secret").textContent = res.secret.replace(/(.{4})/g, "$1 ").trim();
  $("codes").replaceChildren();
  $("totp-box").hidden = false;
};
$("totp-form").addEventListener("submit", async (ev) => {
  ev.preventDefault();
  try {
    const res = await api("/api/totp/enable", { method: "POST", body: { ticket, code: $("totp-code").value } });
    $("qr").replaceChildren();
    $("totp-form").hidden = true;
    $("codes").replaceChildren(el("li", { class: "codes-title", text: "Neue Wiederherstellungscodes – sicher aufbewahren:" }),
      ...res.recovery_codes.map((c) => el("li", { text: c })));
    toast("Zwei-Faktor-Anmeldung aktiv", "ok");
  } catch (err) {
    toast(err.message, "error");
  }
});

await load();
setInterval(load, 15000);
