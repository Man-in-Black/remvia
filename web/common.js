// Gemeinsame Helfer für alle Seiten: API-Aufrufe, Kopfzeile, Meldungen.

export const $ = (id) => document.getElementById(id);

export async function api(path, { method = "GET", body } = {}) {
  const res = await fetch(path, {
    method,
    headers: body !== undefined ? { "Content-Type": "application/json" } : {},
    body: body !== undefined ? JSON.stringify(body) : undefined,
    credentials: "same-origin",
  });
  let data = null;
  try { data = await res.json(); } catch { /* leer */ }
  if (!res.ok) {
    const err = new Error(data?.error ?? `Fehler ${res.status}`);
    err.status = res.status;
    throw err;
  }
  return data;
}

let infoCache = null;
export async function serverInfo(force = false) {
  if (!infoCache || force) infoCache = await api("/api/info");
  return infoCache;
}

export function toast(text, kind = "") {
  let box = document.querySelector(".toasts");
  if (!box) {
    box = document.createElement("div");
    box.className = "toasts";
    document.body.append(box);
  }
  const t = document.createElement("div");
  t.className = `toast ${kind}`;
  t.textContent = text;
  box.append(t);
  setTimeout(() => t.remove(), 5000);
}

export const formatId = (id) => String(id).replace(/(\d{3})(?=\d)/g, "$1 ");

export function el(tag, props = {}, ...children) {
  const e = document.createElement(tag);
  for (const [k, v] of Object.entries(props)) {
    if (k === "class") e.className = v;
    else if (k === "text") e.textContent = v;
    else if (k.startsWith("on")) e.addEventListener(k.slice(2), v);
    else if (v === true) e.setAttribute(k, "");
    else if (v !== false && v != null) e.setAttribute(k, v);
  }
  for (const c of children.flat()) if (c != null) e.append(c);
  return e;
}

export function formatTime(ts) {
  if (!ts) return "–";
  return new Date(ts * 1000).toLocaleString("de-DE", { dateStyle: "short", timeStyle: "short" });
}

/// Kopfzeile mit Navigation; liefert die Server-Infos.
export async function renderTopbar(active) {
  const bar = document.querySelector(".topbar");
  let info;
  try {
    info = await serverInfo();
  } catch {
    info = { server_name: "Remvia", user: null };
  }
  const brand = el("a", { class: "brand", href: "/" }, el("img", { class: "logo", src: "/remvia.svg", alt: "" }), info.server_name);
  const nav = el("nav", { class: "nav" });
  const link = (href, text, key) => el("a", { href, text, class: key === active ? "active" : "" });
  nav.append(link("/", "Verbinden", "connect"));
  if (info.user) {
    nav.append(link("/book.html", "Adressbuch", "book"));
    if (info.user.is_admin) nav.append(link("/admin.html", "Verwaltung", "admin"));
    const who = el("span", { class: "who", text: info.user.display_name || info.user.username });
    const out = el("button", { class: "ghost", type: "button", text: "Abmelden" });
    out.onclick = async () => {
      await api("/api/logout", { method: "POST", body: {} }).catch(() => {});
      location.href = "/login.html";
    };
    nav.append(who, out);
  } else if (!info.setup_needed) {
    nav.append(link(`/login.html?next=${encodeURIComponent(location.pathname + location.search)}`, "Anmelden", "login"));
  }
  const status = bar.querySelector(".status");
  bar.replaceChildren(brand, nav);
  if (status) bar.append(status);
  document.title = info.server_name;
  return info;
}

/// Seite nur für angemeldete Benutzer.
export async function requireLogin(adminOnly = false) {
  const info = await serverInfo();
  if (!info.user) {
    location.href = `/login.html?next=${encodeURIComponent(location.pathname + location.search)}`;
    throw new Error("nicht angemeldet");
  }
  if (adminOnly && !info.user.is_admin) {
    location.href = "/book.html";
    throw new Error("kein Admin");
  }
  return info;
}
