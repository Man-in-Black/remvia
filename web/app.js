// Remvia Web-Viewer (Etappe 1).
// Signaling über /ws/viewer, Bild und Eingaben per WebRTC direkt zum Agent.

const $ = (id) => document.getElementById(id);

const ui = {
  status: $("status"),
  home: $("home"),
  session: $("session"),
  form: $("connect-form"),
  deviceId: $("device-id"),
  devices: $("devices"),
  refresh: $("refresh"),
  title: $("session-title"),
  stats: $("session-stats"),
  disconnect: $("disconnect"),
  video: $("screen"),
  hint: $("stage-hint"),
};

let ws = null;
let current = null; // { id, pc, input, pendingIce: [] , statsTimer }

// ---------------------------------------------------------------- Signaling

function connectSignaling() {
  const proto = location.protocol === "https:" ? "wss:" : "ws:";
  ws = new WebSocket(`${proto}//${location.host}/ws/viewer`);

  ws.onopen = () => {
    setStatus("Server verbunden", true);
    send({ type: "list_devices" });
  };
  ws.onclose = () => {
    setStatus("Server getrennt – neuer Versuch …", false);
    endSession("Verbindung zum Server verloren");
    setTimeout(connectSignaling, 2000);
  };
  ws.onmessage = (ev) => handleMessage(JSON.parse(ev.data));
}

function send(msg) {
  if (ws && ws.readyState === WebSocket.OPEN) ws.send(JSON.stringify(msg));
}

async function handleMessage(msg) {
  switch (msg.type) {
    case "devices":
      renderDevices(msg.devices);
      break;
    case "session_started":
      startSession(msg);
      break;
    case "offer":
      if (current?.id === msg.session_id) await onOffer(msg.sdp);
      break;
    case "ice_candidate":
      if (current?.id === msg.session_id) await onRemoteIce(msg.candidate);
      break;
    case "session_closed":
      if (current?.id === msg.session_id) endSession(msg.reason);
      break;
    case "error":
      alert(msg.message);
      break;
  }
}

// ---------------------------------------------------------------- Geräte

function renderDevices(devices) {
  ui.devices.replaceChildren();
  if (!devices.length) {
    const li = document.createElement("li");
    li.className = "empty";
    li.textContent = "Keine Geräte online";
    ui.devices.append(li);
    return;
  }
  for (const d of devices) {
    const li = document.createElement("li");
    const info = document.createElement("div");
    const name = document.createElement("div");
    name.className = "device-name";
    name.textContent = d.hostname;
    const meta = document.createElement("div");
    meta.className = "device-meta";
    meta.textContent = `${formatId(d.device_id)} · ${osName(d.os)} · v${d.agent_version}`;
    info.append(name, meta);
    const btn = document.createElement("button");
    btn.textContent = "Verbinden";
    btn.onclick = () => send({ type: "connect", device_id: d.device_id });
    li.append(info, btn);
    ui.devices.append(li);
  }
}

const formatId = (id) => id.replace(/(\d{3})(?=\d)/g, "$1 ");
const osName = (os) => ({ windows: "Windows", linux: "Linux", macos: "macOS" })[os] ?? os;

// ---------------------------------------------------------------- WebRTC

function startSession({ session_id, device, ice_servers }) {
  endSession();
  const pc = new RTCPeerConnection({ iceServers: ice_servers });
  current = { id: session_id, pc, input: null, pendingIce: [], statsTimer: null };

  pc.ontrack = (ev) => {
    ui.video.srcObject = ev.streams[0] ?? new MediaStream([ev.track]);
  };
  pc.ondatachannel = (ev) => {
    if (ev.channel.label === "input") current.input = ev.channel;
  };
  pc.onicecandidate = (ev) => {
    if (ev.candidate) {
      send({ type: "ice_candidate", session_id, candidate: ev.candidate.toJSON() });
    }
  };
  pc.onconnectionstatechange = () => {
    ui.stats.textContent = `WebRTC: ${pc.connectionState}`;
    if (pc.connectionState === "failed") endSession("WebRTC-Verbindung fehlgeschlagen");
  };

  ui.title.textContent = `${device.hostname} (${formatId(device.device_id)})`;
  ui.hint.hidden = false;
  ui.home.hidden = true;
  ui.session.hidden = false;
  ui.video.focus();
  current.statsTimer = setInterval(updateStats, 1000);
}

async function onOffer(sdp) {
  const { pc, id } = current;
  await pc.setRemoteDescription({ type: "offer", sdp });
  for (const c of current.pendingIce.splice(0)) await pc.addIceCandidate(c);
  const answer = await pc.createAnswer();
  await pc.setLocalDescription(answer);
  send({ type: "answer", session_id: id, sdp: pc.localDescription.sdp });
}

async function onRemoteIce(candidate) {
  const { pc } = current;
  if (!pc.remoteDescription) {
    current.pendingIce.push(candidate);
  } else {
    await pc.addIceCandidate(candidate);
  }
}

function endSession(reason) {
  if (!current) return;
  const { pc, id, statsTimer } = current;
  clearInterval(statsTimer);
  send({ type: "disconnect", session_id: id });
  pc.close();
  current = null;
  ui.video.srcObject = null;
  ui.session.hidden = true;
  ui.home.hidden = false;
  if (reason) setStatus(`Sitzung beendet: ${reason}`, ws?.readyState === WebSocket.OPEN);
  send({ type: "list_devices" });
}

let lastBytes = 0;
async function updateStats() {
  if (!current) return;
  const stats = await current.pc.getStats();
  stats.forEach((r) => {
    if (r.type === "inbound-rtp" && r.kind === "video") {
      const kbps = Math.round(((r.bytesReceived - lastBytes) * 8) / 1000);
      lastBytes = r.bytesReceived;
      const res = r.frameWidth ? `${r.frameWidth}×${r.frameHeight}` : "–";
      ui.stats.textContent = `${res} · ${Math.round(r.framesPerSecond ?? 0)} fps · ${kbps} kbit/s`;
      if (r.framesDecoded > 0) ui.hint.hidden = true;
    }
  });
}

// ---------------------------------------------------------------- Eingaben

function sendInput(ev) {
  const ch = current?.input;
  if (ch && ch.readyState === "open") ch.send(JSON.stringify(ev));
}

// Rechnet Mauskoordinaten auf 0..1 relativ zum sichtbaren Videobild um
// (berücksichtigt die Ränder durch object-fit: contain).
function normalize(e) {
  const v = ui.video;
  const rect = v.getBoundingClientRect();
  const vw = v.videoWidth || rect.width;
  const vh = v.videoHeight || rect.height;
  const scale = Math.min(rect.width / vw, rect.height / vh);
  const w = vw * scale;
  const h = vh * scale;
  const left = rect.left + (rect.width - w) / 2;
  const top = rect.top + (rect.height - h) / 2;
  const clamp = (n) => Math.min(1, Math.max(0, n));
  return { x: clamp((e.clientX - left) / w), y: clamp((e.clientY - top) / h) };
}

const BUTTONS = ["left", "middle", "right", "back", "forward"];

ui.video.addEventListener("mousemove", (e) => sendInput({ type: "mouse_move", ...normalize(e) }));
ui.video.addEventListener("mousedown", (e) => {
  ui.video.focus();
  sendInput({ type: "mouse_move", ...normalize(e) });
  sendInput({ type: "mouse_button", button: BUTTONS[e.button] ?? "left", down: true });
  e.preventDefault();
});
ui.video.addEventListener("mouseup", (e) => {
  sendInput({ type: "mouse_button", button: BUTTONS[e.button] ?? "left", down: false });
  e.preventDefault();
});
ui.video.addEventListener("contextmenu", (e) => e.preventDefault());
// Mausrad: Zeilen/Seiten in Pixel umrechnen (eine Raste ≈ 100 px).
const WHEEL_SCALE = { 0: 1, 1: 33, 2: 800 };
ui.video.addEventListener("wheel", (e) => {
  const k = WHEEL_SCALE[e.deltaMode] ?? 1;
  sendInput({ type: "wheel", dx: e.deltaX * k, dy: e.deltaY * k });
  e.preventDefault();
}, { passive: false });

// Gedrückte Tasten merken, um sie bei Fokusverlust loszulassen
// (sonst bleibt z. B. Strg auf dem fernen Rechner „hängen“).
const pressedKeys = new Set();
ui.video.addEventListener("keydown", (e) => {
  e.preventDefault();
  if (e.repeat) return; // Wiederholung übernimmt das ferne System
  pressedKeys.add(e.code);
  sendInput({ type: "key", code: e.code, down: true });
});
ui.video.addEventListener("keyup", (e) => {
  e.preventDefault();
  pressedKeys.delete(e.code);
  sendInput({ type: "key", code: e.code, down: false });
});
function releaseAllKeys() {
  for (const code of pressedKeys) sendInput({ type: "key", code, down: false });
  pressedKeys.clear();
}
ui.video.addEventListener("blur", releaseAllKeys);
window.addEventListener("blur", releaseAllKeys);
document.addEventListener("visibilitychange", () => { if (document.hidden) releaseAllKeys(); });

// ---------------------------------------------------------------- UI

function setStatus(text, online) {
  ui.status.textContent = text;
  ui.status.classList.toggle("online", !!online);
}

ui.form.addEventListener("submit", (e) => {
  e.preventDefault();
  const id = ui.deviceId.value.replace(/\D/g, "");
  if (id.length !== 9) return alert("Die Geräte-ID hat 9 Ziffern.");
  send({ type: "connect", device_id: id });
});
ui.refresh.onclick = () => send({ type: "list_devices" });
ui.disconnect.onclick = () => endSession("Getrennt");
setInterval(() => { if (!current) send({ type: "list_devices" }); }, 5000);

connectSignaling();
