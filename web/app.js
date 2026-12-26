// Remvia Web-Viewer.
//
// Signaling über /ws/viewer. Bild, Eingaben, Steuerung und Dateien laufen per
// WebRTC (DTLS, Ende-zu-Ende verschlüsselt) direkt zum Agent. Klappt keine
// Direktverbindung (z. B. hinter einem Cloudflare-Tunnel ohne UDP), läuft die
// Sitzung über das Relay: ECDH (P-256) + AES-256-GCM über den
// Signaling-WebSocket, Bild per WebCodecs dekodiert.
//
// Anmeldung: Der Agent schickt eine Challenge. Mit Kennwort antwortet der
// Viewer mit HMAC(PBKDF2(kennwort, salt), nonce + beide DTLS-Fingerabdrücke);
// das Kennwort verlässt den Browser nie. Ohne Kennwort bittet er um
// Bestätigung am Gerät; beide Seiten zeigen denselben Sicherheitscode.

import { renderTopbar } from "./common.js";

const $ = (id) => document.getElementById(id);

const ui = {
  status: $("status"),
  home: $("home"),
  session: $("session"),
  form: $("connect-form"),
  deviceId: $("device-id"),
  password: $("password"),
  forceRelay: $("force-relay"),
  canvas: $("screen-canvas"),
  viewerName: $("viewer-name"),
  insecureHint: $("insecure-hint"),
  devices: $("devices"),
  refresh: $("refresh"),
  title: $("session-title"),
  secure: $("secure"),
  secureCode: $("secure-code"),
  stats: $("session-stats"),
  monitor: $("monitor-select"),
  resolution: $("resolution-select"),
  keys: $("keys-select"),
  quality: $("quality-select"),
  btnRealtime: $("btn-realtime"),
  btnAudio: $("btn-audio"),
  btnPointerLock: $("btn-pointer-lock"),
  clipWrap: $("clip-wrap"),
  clipToggle: $("clip-toggle"),
  typeClip: $("type-clip"),
  btnFiles: $("btn-files"),
  btnChat: $("btn-chat"),
  chatBadge: $("chat-badge"),
  disconnect: $("disconnect"),
  video: $("screen"),
  audio: $("remote-audio"),
  hint: $("stage-hint"),
  auth: $("auth"),
  authTitle: $("auth-title"),
  authText: $("auth-text"),
  authCodeRow: $("auth-code-row"),
  authCode: $("auth-code"),
  authForm: $("auth-form"),
  authPassword: $("auth-password"),
  authConfirm: $("auth-confirm"),
  authCancel: $("auth-cancel"),
  panel: $("panel"),
  panelChat: $("panel-chat"),
  panelFiles: $("panel-files"),
  chatLog: $("chat-log"),
  chatForm: $("chat-form"),
  chatInput: $("chat-input"),
  drop: $("drop"),
  fileInput: $("file-input"),
  transfers: $("transfers"),
  dirUp: $("dir-up"),
  dirPath: $("dir-path"),
  dirList: $("dir-list"),
  toast: $("toast"),
};

const secureContext = window.isSecureContext && !!crypto.subtle;
ui.insecureHint.hidden = secureContext;

let ws = null;
// Aktuelle Sitzung: { id, device, pc, channels, challenge, password, … }
let current = null;

// ---------------------------------------------------------------- Hilfen

const formatId = (id) => id.replace(/(\d{3})(?=\d)/g, "$1 ");
const osName = (os) => ({ windows: "Windows", linux: "Linux", macos: "macOS", android: "Android" })[os] ?? os;
const hex = (buf) => [...new Uint8Array(buf)].map((b) => b.toString(16).padStart(2, "0")).join("");
const unhex = (s) => new Uint8Array(s.match(/../g).map((h) => parseInt(h, 16)));
const enc = new TextEncoder();
const dec = new TextDecoder();

function formatSize(n) {
  if (n < 1024) return `${n} B`;
  const u = ["KB", "MB", "GB", "TB"];
  let i = -1;
  do { n /= 1024; i++; } while (n >= 1024 && i < u.length - 1);
  return `${n.toFixed(n < 10 ? 1 : 0)} ${u[i]}`;
}

let toastTimer;
function toast(text) {
  ui.toast.textContent = text;
  ui.toast.hidden = false;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => (ui.toast.hidden = true), 4000);
}

function setStatus(text, online) {
  ui.status.textContent = text;
  ui.status.classList.toggle("online", !!online);
}

const store = {
  get: (k) => { try { return localStorage.getItem(k); } catch { return null; } },
  set: (k, v) => { try { localStorage.setItem(k, v); } catch { /* egal */ } },
};
ui.viewerName.value = store.get("remvia.name") ?? "";

// ---------------------------------------------------------------- Krypto

function sdpFingerprint(sdp) {
  const m = sdp.match(/^a=fingerprint:\S+ (\S+)/m);
  return m ? m[1].toUpperCase() : null;
}

function fingerprints(pc) {
  return {
    agent: sdpFingerprint(pc.remoteDescription?.sdp ?? ""),
    viewer: sdpFingerprint(pc.localDescription?.sdp ?? ""),
  };
}

async function securityCode(agentFp, viewerFp) {
  const d = await crypto.subtle.digest("SHA-256", enc.encode(`remvia-sas-v1|${agentFp}|${viewerFp}`));
  const n = new DataView(d).getUint32(0) % 1_000_000;
  const s = String(n).padStart(6, "0");
  return `${s.slice(0, 3)} ${s.slice(3)}`;
}

async function authResponse(password, saltHex, iterations, message) {
  const base = await crypto.subtle.importKey("raw", enc.encode(password), "PBKDF2", false, ["deriveBits"]);
  const bits = await crypto.subtle.deriveBits(
    { name: "PBKDF2", hash: "SHA-256", salt: unhex(saltHex), iterations },
    base,
    256,
  );
  const key = await crypto.subtle.importKey("raw", bits, { name: "HMAC", hash: "SHA-256" }, false, ["sign"]);
  return hex(await crypto.subtle.sign("HMAC", key, enc.encode(message)));
}

// ---------------------------------------------------------------- Relay

const RELAY = { CONTROL: 1, INPUT: 2, FILE_TEXT: 3, FILE_DATA: 4, VIDEO: 5, KEYFRAME_REQUEST: 6, AUDIO: 7 };
const VIDEO_KEYFRAME = 1;
const VIDEO_LAST = 2;
const b64 = (buf) => btoa(String.fromCharCode(...new Uint8Array(buf)));
const unb64 = (s) => Uint8Array.from(atob(s), (c) => c.charCodeAt(0));
function concat(...parts) {
  const out = new Uint8Array(parts.reduce((n, p) => n + p.byteLength, 0));
  let off = 0;
  for (const p of parts) {
    out.set(new Uint8Array(p.buffer ?? p, p.byteOffset ?? 0, p.byteLength), off);
    off += p.byteLength;
  }
  return out;
}
const relayFingerprint = async (raw) =>
  "RELAY " + hex(await crypto.subtle.digest("SHA-256", raw)).toUpperCase();
function relayNonce(n) {
  const iv = new Uint8Array(12);
  new DataView(iv.buffer).setBigUint64(4, BigInt(n));
  return iv;
}
// Schlüssel je Richtung, wie remvia-core/src/relay.rs (Channel::from_shared).
async function deriveRelayKeys(shared, agentPub, viewerPub) {
  const ikm = await crypto.subtle.importKey("raw", shared, "HKDF", false, ["deriveBits"]);
  const derive = async (label, usage) => {
    const bits = await crypto.subtle.deriveBits(
      { name: "HKDF", hash: "SHA-256", salt: enc.encode("remvia-relay-v1"), info: concat(enc.encode(label), agentPub, viewerPub) },
      ikm,
      256,
    );
    return crypto.subtle.importKey("raw", bits, "AES-GCM", false, [usage]);
  };
  return {
    send: await derive("remvia v2a", "encrypt"),
    recv: await derive("remvia a2v", "decrypt"),
    a2vEncrypt: () => derive("remvia a2v", "encrypt"), // nur für den Selbsttest
  };
}

// Verschlüsselter Kanal über den Signaling-WebSocket. Reihenfolge von
// Ver-/Entschlüsselung wird über Promise-Ketten erzwungen (implizite Zähler).
class RelayLink {
  constructor(sessionId, keyPair) {
    this.sid = enc.encode(sessionId);
    this.keyPair = keyPair;
    this.keys = null;
    this.sendCtr = 0;
    this.recvCtr = 0;
    this.sendChain = Promise.resolve();
    this.recvChain = Promise.resolve();
    this.queue = [];
    this.pending = 0;
    this.failed = false;
    this.onframe = () => {};
  }

  async accept(agentKeyB64) {
    const agentPub = unb64(agentKeyB64);
    const viewerPub = new Uint8Array(await crypto.subtle.exportKey("raw", this.keyPair.publicKey));
    const peer = await crypto.subtle.importKey("raw", agentPub, { name: "ECDH", namedCurve: "P-256" }, false, []);
    const shared = await crypto.subtle.deriveBits({ name: "ECDH", public: peer }, this.keyPair.privateKey, 256);
    this.keys = await deriveRelayKeys(shared, agentPub, viewerPub);
    const fp = { agent: await relayFingerprint(agentPub), viewer: await relayFingerprint(viewerPub) };
    for (const f of this.queue.splice(0)) this.receive(f);
    return fp;
  }

  send(kind, data) {
    const bytes = typeof data === "string" ? enc.encode(data) : new Uint8Array(data.buffer ?? data, data.byteOffset ?? 0, data.byteLength);
    const plain = new Uint8Array(1 + bytes.byteLength);
    plain[0] = kind;
    plain.set(bytes, 1);
    this.pending += plain.byteLength;
    this.sendChain = this.sendChain.then(async () => {
      if (!this.keys || this.failed) return;
      const ct = await crypto.subtle.encrypt({ name: "AES-GCM", iv: relayNonce(this.sendCtr++) }, this.keys.send, plain);
      this.pending -= plain.byteLength;
      if (ws?.readyState === WebSocket.OPEN) ws.send(concat(this.sid, new Uint8Array(ct)));
    });
  }

  receive(frame) {
    if (!this.keys) return void this.queue.push(frame);
    this.recvChain = this.recvChain.then(async () => {
      if (this.failed) return;
      let plain;
      try {
        plain = new Uint8Array(
          await crypto.subtle.decrypt({ name: "AES-GCM", iv: relayNonce(this.recvCtr) }, this.keys.recv, frame),
        );
      } catch {
        this.failed = true;
        endSession("Relay-Daten ungültig (manipuliert oder verloren)");
        return;
      }
      this.recvCtr++;
      this.onframe(plain[0], plain.subarray(1));
    });
  }

  get bufferedAmount() {
    return this.pending + (ws?.bufferedAmount ?? 0);
  }
}

// Ersatz für RTCDataChannel, damit der übrige Code beide Wege gleich nutzt.
class RelayChannel extends EventTarget {
  constructor(link, label) {
    super();
    this.link = link;
    this.label = label;
    this.readyState = "open";
  }
  get bufferedAmount() {
    return this.link.bufferedAmount;
  }
  send(data) {
    const kind = this.label === "control" ? RELAY.CONTROL
      : this.label === "input" ? RELAY.INPUT
      : typeof data === "string" ? RELAY.FILE_TEXT : RELAY.FILE_DATA;
    this.link.send(kind, data);
  }
}

// Wartet, bis der Sendepuffer eines Kanals abgebaut ist.
function waitDrain(ch) {
  if (ch instanceof RelayChannel) {
    return new Promise((resolve) => {
      const t = setInterval(() => {
        if (ch.bufferedAmount < 256 * 1024 || ch.readyState !== "open") {
          clearInterval(t);
          resolve();
        }
      }, 30);
    });
  }
  return new Promise((r) => ch.addEventListener("bufferedamountlow", r, { once: true }));
}

// Selbsttest gegen feste Werte aus Rust (remvia-core: auth::known_vectors,
// relay::known_vector).
window.remviaSelfTest = async () => {
  const salt = "01".repeat(16);
  const r = await authResponse("geheim123", salt, 1000, "remvia-auth-v1|00ff|AA:BB|CC:DD");
  const c = await securityCode("AA:BB", "CC:DD");
  const keys = await deriveRelayKeys(new Uint8Array(32).fill(7), new Uint8Array(65).fill(1), new Uint8Array(65).fill(2));
  const ct = await crypto.subtle.encrypt({ name: "AES-GCM", iv: relayNonce(0) }, await keys.a2vEncrypt(), new Uint8Array([1, 104, 105]));
  return r === "1ae54845722a03f7b20f8ccde299036005290999418ce6a937f1d20fa6759173"
    && c === "717 963"
    && hex(ct) === "d618db238989e1424249e0838b8848b6d80a72";
};

// ---------------------------------------------------------------- Signaling

function connectSignaling() {
  const proto = location.protocol === "https:" ? "wss:" : "ws:";
  ws = new WebSocket(`${proto}//${location.host}/ws/viewer`);
  ws.binaryType = "arraybuffer";
  ws.onopen = () => {
    setStatus(location.protocol === "https:" ? "Server verbunden (TLS)" : "Server verbunden", true);
    send({ type: "list_devices" });
  };
  ws.onclose = () => {
    setStatus("Server getrennt – neuer Versuch …", false);
    endSession("Verbindung zum Server verloren");
    setTimeout(connectSignaling, 2000);
  };
  ws.onmessage = (ev) => {
    if (typeof ev.data === "string") return handleSignal(JSON.parse(ev.data));
    // Relay-Rahmen: 36 Byte Sitzungs-ID + verschlüsselter Inhalt.
    const sid = new TextDecoder().decode(new Uint8Array(ev.data, 0, 36));
    if (current?.relay && current.id === sid) current.relay.receive(ev.data.slice(36));
  };
}

function send(msg) {
  if (ws && ws.readyState === WebSocket.OPEN) ws.send(JSON.stringify(msg));
}

async function handleSignal(msg) {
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
    case "relay_accept":
      if (current?.id === msg.session_id && current.relay) await onRelayAccept(msg.key);
      break;
    case "ice_candidate":
      if (current?.id === msg.session_id) await onRemoteIce(msg.candidate);
      break;
    case "session_closed":
      if (current?.id === msg.session_id) endSession(current.endReason ?? msg.reason);
      break;
    case "error":
      toast(msg.message);
      break;
  }
}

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
    btn.onclick = () => connect(d.device_id);
    li.append(info, btn);
    ui.devices.append(li);
  }
}

async function connect(deviceId, opts = {}) {
  store.set("remvia.name", ui.viewerName.value.trim());
  store.set("remvia.relay", ui.forceRelay.checked ? "1" : "0");
  pendingPassword = opts.password ?? ui.password.value;
  ui.password.value = "";
  const relay = opts.relay ?? ui.forceRelay.checked;
  pendingRelay = null;
  if (relay) {
    if (!secureContext || typeof VideoDecoder === "undefined") {
      return toast("Relay braucht HTTPS und einen Browser mit WebCodecs (Chrome, Edge, Firefox ab 130, Safari ab 17).");
    }
    pendingRelay = await crypto.subtle.generateKey({ name: "ECDH", namedCurve: "P-256" }, false, ["deriveBits"]);
    const raw = await crypto.subtle.exportKey("raw", pendingRelay.publicKey);
    return send({ type: "connect", device_id: deviceId, relay_key: b64(raw) });
  }
  send({ type: "connect", device_id: deviceId });
}
let pendingPassword = "";
let pendingRelay = null;
ui.forceRelay.checked = store.get("remvia.relay") === "1";

// ---------------------------------------------------------------- WebRTC

// Ohne Direktverbindung nach dieser Zeit automatisch auf das Relay wechseln.
const ICE_TIMEOUT_MS = 10_000;

function startSession({ session_id, device, ice_servers }) {
  endSession();
  const relayKeys = pendingRelay;
  pendingRelay = null;
  const pc = relayKeys ? null : new RTCPeerConnection({ iceServers: ice_servers });
  current = {
    id: session_id,
    device,
    pc,
    relay: relayKeys ? new RelayLink(session_id, relayKeys) : null,
    fp: null,
    video: null,
    iceTimer: null,
    ch: {},
    pendingIce: [],
    statsTimer: null,
    lastBytes: 0,
    challenge: null,
    password: pendingPassword,
    authorized: false,
    info: null,
    endReason: null,
    unread: 0,
    clipLast: null,
    dir: null,
    download: null,
    realtime: false,
    audioOn: false,
    audioCtx: null,
    audioDec: null,
    audioNextTime: 0,
  };
  pendingPassword = "";

  if (pc) {
    pc.ontrack = (ev) => {
      if (ev.track.kind === "audio") {
        ui.audio.srcObject = new MediaStream([ev.track]);
        ui.audio.muted = !current?.audioOn;
      } else {
        ui.video.srcObject = new MediaStream([ev.track]);
      }
      if (current?.realtime) applyReceiverLatency(pc, true);
    };
    pc.ondatachannel = (ev) => setupChannel(ev.channel);
    pc.onicecandidate = (ev) => {
      if (ev.candidate) send({ type: "ice_candidate", session_id, candidate: ev.candidate.toJSON() });
    };
    pc.onconnectionstatechange = () => {
      if (pc.connectionState === "connected") clearTimeout(current?.iceTimer);
      if (pc.connectionState === "failed") fallbackToRelay("WebRTC-Verbindung fehlgeschlagen");
    };
    current.iceTimer = setTimeout(() => {
      if (pc.connectionState !== "connected") fallbackToRelay("Keine Direktverbindung");
    }, ICE_TIMEOUT_MS);
  }
  ui.video.hidden = !pc;
  ui.canvas.hidden = !!pc;

  ui.title.textContent = `${device.hostname} (${formatId(device.device_id)})`;
  ui.hint.textContent = "Verbinde …";
  ui.hint.hidden = false;
  ui.secure.hidden = true;
  ui.stats.textContent = "";
  for (const el of [ui.monitor, ui.keys, ui.quality, ui.btnRealtime, ui.btnAudio, ui.btnPointerLock, ui.clipWrap, ui.typeClip, ui.btnFiles, ui.btnChat]) el.hidden = true;
  ui.btnRealtime.classList.remove("active");
  ui.btnAudio.classList.remove("active");
  ui.btnAudio.textContent = "🔇 Audio";
  ui.btnPointerLock.classList.remove("active");
  ui.quality.disabled = false;
  ui.clipToggle.checked = false;
  ui.chatLog.replaceChildren();
  ui.transfers.replaceChildren();
  closePanel();
  ui.home.hidden = true;
  ui.session.hidden = false;
  current.statsTimer = setInterval(updateStats, 1000);
}

async function onOffer(sdp) {
  const { pc, id } = current;
  await pc.setRemoteDescription({ type: "offer", sdp });
  for (const c of current.pendingIce.splice(0)) await pc.addIceCandidate(c);
  await pc.setLocalDescription(await pc.createAnswer());
  send({ type: "answer", session_id: id, sdp: pc.localDescription.sdp });

  await setFingerprints(fingerprints(pc), "DTLS");
}

async function setFingerprints(fp, how) {
  current.fp = fp;
  if (fp.agent && fp.viewer && crypto.subtle) {
    current.code = await securityCode(fp.agent, fp.viewer);
    ui.secureCode.textContent = current.code;
    ui.secure.title =
      `Ende-zu-Ende verschlüsselt (${how}). Der Sicherheitscode muss mit dem auf dem Gerät übereinstimmen.`;
    ui.secure.hidden = false;
  }
}

// WebRTC kam nicht zustande → gleiche Sitzung neu über das Relay aufbauen.
function fallbackToRelay(reason) {
  if (!current?.pc || current.authorized || current.triedRelay) {
    if (current && !current.authorized) endSession(reason);
    return;
  }
  const deviceId = current.device.device_id;
  const password = current.password;
  if (!secureContext || typeof VideoDecoder === "undefined") return endSession(reason);
  toast(`${reason} – verbinde über den Server (Relay) …`);
  endSession();
  connect(deviceId, { relay: true, password });
}

async function onRelayAccept(agentKey) {
  const link = current.relay;
  link.onframe = onRelayFrame;
  const fp = await link.accept(agentKey);
  for (const label of ["input", "control", "files"]) current.ch[label] = new RelayChannel(link, label);
  current.video = { decoder: null, parts: [], needKey: true, frames: 0, bytes: 0, lastKeyReq: 0 };
  await setFingerprints(fp, "Relay, AES-256-GCM");
}

function onRelayFrame(kind, data) {
  switch (kind) {
    case RELAY.CONTROL:
      return onControl(JSON.parse(dec.decode(data)));
    case RELAY.FILE_TEXT:
      return onFileMessage(dec.decode(data));
    case RELAY.FILE_DATA:
      return onFileMessage(data.slice().buffer);
    case RELAY.VIDEO:
      return onRelayVideo(data);
    case RELAY.AUDIO:
      return onRelayAudio(data);
  }
}

function onRelayAudio(data) {
  if (!current?.audioOn || typeof AudioDecoder === "undefined") return;
  if (!current.audioCtx) {
    current.audioCtx = new AudioContext({ sampleRate: 48000, latencyHint: "interactive" });
    current.audioNextTime = 0;
  }
  if (!current.audioDec || current.audioDec.state === "closed") {
    current.audioDec = new AudioDecoder({
      output: (audioData) => {
        const ctx = current?.audioCtx;
        if (!ctx || !current?.audioOn) {
          audioData.close();
          return;
        }
        const chs = audioData.numberOfChannels;
        const frames = audioData.numberOfFrames;
        const buf = ctx.createBuffer(chs, frames, audioData.sampleRate);
        for (let ch = 0; ch < chs; ch++) {
          const plane = new Float32Array(frames);
          audioData.copyTo(plane, { planeIndex: ch, format: "f32-planar" });
          buf.copyToChannel(plane, ch);
        }
        audioData.close();
        const src = ctx.createBufferSource();
        src.buffer = buf;
        src.connect(ctx.destination);
        const now = ctx.currentTime;
        if (current.audioNextTime < now || current.audioNextTime > now + 0.15) {
          current.audioNextTime = now + 0.02;
        }
        src.start(current.audioNextTime);
        current.audioNextTime += buf.duration;
      },
      error: (e) => console.warn("AudioDecoder:", e),
    });
    current.audioDec.configure({ codec: "opus", sampleRate: 48000, numberOfChannels: 2 });
  }
  try {
    current.audioDec.decode(new EncodedAudioChunk({
      type: "key",
      timestamp: Math.round(performance.now() * 1000),
      data,
    }));
  } catch { /* einzelnes Paket überspringen */ }
}

function requestKeyframe() {
  const v = current?.video;
  if (!v || performance.now() - v.lastKeyReq < 1000) return;
  v.lastKeyReq = performance.now();
  current.relay.send(RELAY.KEYFRAME_REQUEST, new Uint8Array(0));
}

function relayDecoder() {
  const ctx = ui.canvas.getContext("2d");
  return new VideoDecoder({
    output: (frame) => {
      if (ui.canvas.width !== frame.displayWidth || ui.canvas.height !== frame.displayHeight) {
        ui.canvas.width = frame.displayWidth;
        ui.canvas.height = frame.displayHeight;
      }
      ctx.drawImage(frame, 0, 0);
      frame.close();
      if (current?.video) current.video.frames++;
      ui.hint.hidden = true;
    },
    error: (e) => {
      console.warn("Decoder:", e);
      if (current?.video) {
        current.video.decoder = null;
        current.video.needKey = true;
        requestKeyframe();
      }
    },
  });
}

function onRelayVideo(chunk) {
  const v = current.video;
  v.bytes += chunk.byteLength;
  v.parts.push(chunk.slice(1));
  if (!(chunk[0] & VIDEO_LAST)) return;
  const data = concat(...v.parts.splice(0));
  const key = !!(chunk[0] & VIDEO_KEYFRAME);
  if (v.needKey && !key) return requestKeyframe();
  if (!v.decoder || v.decoder.state === "closed") {
    v.decoder = relayDecoder();
    const codec = current.codec === "h264" ? "avc1.42e01f" : "vp8";
    v.decoder.configure({ codec, optimizeForLatency: true });
  }
  v.needKey = false;
  v.decoder.decode(new EncodedVideoChunk({ type: key ? "key" : "delta", timestamp: Math.round(performance.now() * 1000), data }));
}

async function onRemoteIce(candidate) {
  if (!current.pc) return;
  if (!current.pc.remoteDescription) current.pendingIce.push(candidate);
  else await current.pc.addIceCandidate(candidate);
}

function endSession(reason) {
  if (!current) return;
  const { pc, id, statsTimer, iceTimer, relay, video, audioDec, audioCtx } = current;
  clearInterval(statsTimer);
  clearTimeout(iceTimer);
  releaseAllKeys();
  if (document.pointerLockElement) document.exitPointerLock?.();
  send({ type: "disconnect", session_id: id });
  pc?.close();
  if (relay) relay.failed = true;
  if (video?.decoder && video.decoder.state !== "closed") video.decoder.close();
  if (audioDec && audioDec.state !== "closed") audioDec.close();
  if (audioCtx) audioCtx.close().catch(() => {});
  for (const ch of Object.values(current.ch)) if (ch instanceof RelayChannel) ch.readyState = "closed";
  current = null;
  ui.video.srcObject = null;
  ui.audio.srcObject = null;
  ui.audio.muted = true;
  ui.resolution.value = "original";
  ui.resolution.hidden = true;
  ui.auth.hidden = true;
  if (document.fullscreenElement) document.exitFullscreen().catch(() => {});
  ui.session.hidden = true;
  ui.home.hidden = false;
  if (reason) {
    setStatus(`Sitzung beendet: ${reason}`, ws?.readyState === WebSocket.OPEN);
    toast(`Sitzung beendet: ${reason}`);
  }
  send({ type: "list_devices" });
}

async function updateStats() {
  if (!current?.authorized) return;
  if (current.relay) {
    const v = current.video;
    if (!v) return;
    const res = ui.canvas.width ? `${ui.canvas.width}×${ui.canvas.height}` : "–";
    ui.stats.textContent = `${res} · ${v.frames} fps · ${Math.round((v.bytes * 8) / 1000)} kbit/s · Relay`;
    v.frames = 0;
    v.bytes = 0;
    return;
  }
  const stats = await current.pc.getStats();
  stats.forEach((r) => {
    if (r.type === "inbound-rtp" && r.kind === "video") {
      const kbps = Math.round(((r.bytesReceived - current.lastBytes) * 8) / 1000);
      current.lastBytes = r.bytesReceived;
      const res = r.frameWidth ? `${r.frameWidth}×${r.frameHeight}` : "–";
      ui.stats.textContent = `${res} · ${Math.round(r.framesPerSecond ?? 0)} fps · ${kbps} kbit/s`;
      if (r.framesDecoded > 0) ui.hint.hidden = true;
    }
  });
}

// ---------------------------------------------------------------- DataChannels

function setupChannel(ch) {
  current.ch[ch.label] = ch;
  if (ch.label === "control") {
    ch.onmessage = (ev) => onControl(JSON.parse(ev.data));
    ch.onclose = () => { if (current) endSession(current.endReason ?? "Verbindung beendet"); };
  } else if (ch.label === "files") {
    ch.binaryType = "arraybuffer";
    ch.bufferedAmountLowThreshold = 256 * 1024;
    ch.onmessage = (ev) => onFileMessage(ev.data);
  }
}

function ctrl(msg) {
  const ch = current?.ch.control;
  if (ch?.readyState === "open") ch.send(JSON.stringify(msg));
}

function onControl(msg) {
  switch (msg.type) {
    case "auth_challenge":
      current.challenge = msg;
      ui.hint.textContent = "Anmeldung …";
      beginAuth();
      break;
    case "auth_result":
      onAuthResult(msg);
      break;
    case "session_info":
      onSessionInfo(msg);
      break;
    case "monitor_changed":
      ui.monitor.value = String(msg.index);
      ui.hint.textContent = "Wechsle Bildschirm …";
      break;
    case "clipboard":
      onRemoteClipboard(msg.text);
      break;
    case "chat":
      addChat(msg.text, false);
      break;
    case "dir_listing":
      renderDir(msg);
      break;
    case "session_ended":
      current.endReason = msg.reason;
      break;
    case "error":
      toast(msg.message);
      break;
  }
}

// ---------------------------------------------------------------- Anmeldung

function showAuth({ title, text, code = false, password = false, confirm = false }) {
  ui.authTitle.textContent = title;
  ui.authText.textContent = text;
  ui.authCodeRow.hidden = !code;
  ui.authCode.textContent = current?.code ?? "–";
  ui.authForm.hidden = !password;
  ui.authConfirm.hidden = !confirm;
  ui.auth.hidden = false;
  if (password) setTimeout(() => ui.authPassword.focus(), 0);
}

async function beginAuth() {
  const c = current.challenge;
  if (current.password && c.password) {
    const pw = current.password;
    current.password = "";
    await sendPassword(pw);
  } else if (c.confirm && !(c.password && c.unattended)) {
    requestConfirm();
  } else if (c.confirm) {
    // Dauerhaftes Kennwort gesetzt: den Benutzer am Gerät nicht ungefragt stören.
    showAuth({
      title: "Kennwort eingeben",
      text: "Geben Sie das Kennwort des Geräts ein oder fragen Sie eine Bestätigung am Gerät an.",
      password: true,
      confirm: true,
    });
  } else {
    showAuth({
      title: "Kennwort erforderlich",
      text: "Dieses Gerät erlaubt nur die Anmeldung mit Kennwort.",
      password: true,
    });
  }
}

async function sendPassword(pw) {
  const c = current.challenge;
  if (!secureContext) {
    showAuth({
      title: "HTTPS erforderlich",
      text: "Die Kennwort-Anmeldung braucht eine sichere Verbindung (HTTPS).",
      confirm: c.confirm,
    });
    return;
  }
  showAuth({ title: "Anmeldung", text: "Kennwort wird geprüft …" });
  const fp = current.fp ?? {};
  const message = `remvia-auth-v1|${c.nonce}|${fp.agent}|${fp.viewer}`;
  const response = await authResponse(pw, c.salt, c.iterations, message);
  ctrl({ type: "auth_password", response, viewer_name: ui.viewerName.value.trim() || null });
}

function requestConfirm() {
  const name = ui.viewerName.value.trim() || "Techniker";
  ctrl({ type: "auth_confirm", viewer_name: name });
  showAuth({
    title: "Warte auf Bestätigung",
    text: "Der Benutzer am Gerät muss den Zugriff zulassen. Nennen Sie ihm bei Bedarf den Sicherheitscode.",
    code: true,
    password: current.challenge.password,
  });
}

function onAuthResult(msg) {
  if (msg.ok) {
    current.authorized = true;
    ui.auth.hidden = true;
    ui.hint.textContent = "Warte auf Bild …";
    surface().focus();
    return;
  }
  const c = current.challenge;
  showAuth({
    title: "Anmeldung fehlgeschlagen",
    text: msg.message ?? "Zugriff verweigert",
    password: c.password,
    confirm: c.confirm,
  });
}

ui.authForm.addEventListener("submit", (e) => {
  e.preventDefault();
  const pw = ui.authPassword.value;
  ui.authPassword.value = "";
  if (pw) sendPassword(pw);
});
ui.authConfirm.onclick = () => requestConfirm();
ui.authCancel.onclick = () => endSession("Abgebrochen");

// ---------------------------------------------------------------- Sitzung

function onSessionInfo(info) {
  current.info = info;
  current.codec = info.codec || "vp8";
  ui.monitor.replaceChildren();
  for (const m of info.monitors) {
    const o = document.createElement("option");
    o.value = String(m.index);
    o.textContent = m.width ? `${m.name} (${m.width}×${m.height})` : m.name;
    ui.monitor.append(o);
  }
  if (info.monitors.length > 1) {
    const o = document.createElement("option");
    o.value = String(ALL_MONITORS);
    o.textContent = "Alle Monitore";
    ui.monitor.append(o);
  }
  ui.monitor.value = String(info.monitor);
  ui.monitor.hidden = info.monitors.length < 2;
  ui.resolution.hidden = !info.resolution_change;
  ui.keys.hidden = !info.control;
  ui.quality.hidden = false;
  ui.quality.value = store.get("remvia.quality") || "balanced";
  if (ui.quality.value !== "balanced") applyQuality();
  ui.btnRealtime.hidden = false;
  ui.btnAudio.hidden = !info.audio;
  ui.btnPointerLock.hidden = !info.control || !document.documentElement.requestPointerLock;
  ui.clipWrap.hidden = !info.clipboard || !secureContext;
  ui.typeClip.hidden = !info.control;
  ui.btnFiles.hidden = !info.files;
  ui.btnChat.hidden = false;

  const wantClip = store.get("remvia.clipboard") !== "0";
  if (info.clipboard && secureContext && wantClip) {
    ui.clipToggle.checked = true;
    setClipboardSync(true);
  }
}

const ALL_MONITORS = 4294967295; // u32::MAX
ui.monitor.onchange = () => ctrl({ type: "select_monitor", index: Number(ui.monitor.value) });

ui.resolution.onchange = () => {
  const val = ui.resolution.value;
  if (val === "original") {
    ctrl({ type: "set_resolution", width: 0, height: 0, virtual_display: false });
  } else if (val === "fit_virtual") {
    const dpr = window.devicePixelRatio || 1;
    const w = Math.max(640, Math.round((window.screen.width * dpr) / 2) * 2);
    const h = Math.max(480, Math.round((window.screen.height * dpr) / 2) * 2);
    ctrl({ type: "set_resolution", width: w, height: h, virtual_display: true });
  } else {
    const virtual_display = val.startsWith("v:");
    const [w, h] = val.replace(/^v:/, "").split("x").map(Number);
    if (w && h) ctrl({ type: "set_resolution", width: w, height: h, virtual_display });
  }
  surface().focus();
};

// Qualitätsstufen: Bildrate und Bitrate.
const QUALITY = {
  balanced: { fps: 30, bitrate_kbps: 4000 },
  best: { fps: 30, bitrate_kbps: 10000 },
  low: { fps: 15, bitrate_kbps: 800 },
};
function applyQuality() {
  const q = QUALITY[ui.quality.value] ?? QUALITY.balanced;
  ctrl({ type: "set_quality", ...q });
}
ui.quality.onchange = () => {
  store.set("remvia.quality", ui.quality.value);
  applyQuality();
  surface().focus();
};

function applyReceiverLatency(pc, lowLatency) {
  if (!pc) return;
  for (const r of pc.getReceivers()) {
    try {
      if ("playoutDelayHint" in r) r.playoutDelayHint = lowLatency ? 0 : null;
      if ("jitterBufferTarget" in r) r.jitterBufferTarget = lowLatency ? 0 : null;
    } catch { /* Browser unterstützt Eigenschaft nicht */ }
  }
}

function setAudio(enabled) {
  if (!current) return;
  current.audioOn = enabled;
  ui.btnAudio.classList.toggle("active", enabled);
  ui.btnAudio.textContent = enabled ? "🔊 Audio" : "🔇 Audio";
  ui.audio.muted = !enabled;
  if (enabled) {
    ui.audio.play?.().catch(() => {});
    current.audioCtx?.resume?.().catch(() => {});
  }
  ctrl({ type: "set_audio", enabled });
}

function setRealtime(enabled) {
  if (!current) return;
  current.realtime = enabled;
  ui.btnRealtime.classList.toggle("active", enabled);
  ui.quality.disabled = enabled;
  applyReceiverLatency(current.pc, enabled);
  ctrl({ type: "set_realtime", enabled });
  if (enabled && current.info?.audio && !current.audioOn) {
    setAudio(true);
  }
  toast(enabled ? "⚡ Echtzeit-Modus aktiv (60 fps, niedrige Latenz)" : "Echtzeit-Modus beendet");
  surface().focus();
}

ui.btnRealtime.onclick = () => setRealtime(!current?.realtime);
ui.btnAudio.onclick = () => {
  setAudio(!current?.audioOn);
  surface().focus();
};
ui.btnPointerLock.onclick = () => {
  const el = surface();
  if (document.pointerLockElement) {
    document.exitPointerLock?.();
  } else {
    el?.requestPointerLock?.();
    el?.focus();
  }
};
document.addEventListener("pointerlockchange", () => {
  const locked = !!document.pointerLockElement;
  ui.btnPointerLock.classList.toggle("active", locked);
  if (locked) toast("🎯 Mausfang aktiv – Esc zum Beenden");
});

// Sondertasten: Tasten nacheinander drücken und rückwärts loslassen.
const COMBOS = {
  ctrl_alt_del: ["ControlLeft", "AltLeft", "Delete"],
  super: ["MetaLeft"],
  alt_tab: ["AltLeft", "Tab"],
  alt_f4: ["AltLeft", "F4"],
  ctrl_esc: ["ControlLeft", "Escape"],
  print: ["PrintScreen"],
};
ui.keys.onchange = () => {
  const combo = COMBOS[ui.keys.value];
  ui.keys.value = "";
  if (!combo) return;
  for (const code of combo) sendInput({ type: "key", code, down: true });
  for (const code of [...combo].reverse()) sendInput({ type: "key", code, down: false });
  surface().focus();
};

// ---------------------------------------------------------------- Zwischenablage

function setClipboardSync(on) {
  store.set("remvia.clipboard", on ? "1" : "0");
  ctrl({ type: "set_clipboard_sync", enabled: on });
  if (on) pushLocalClipboard();
}
ui.clipToggle.onchange = () => setClipboardSync(ui.clipToggle.checked);

async function readLocalClipboard() {
  try {
    return await navigator.clipboard.readText();
  } catch {
    return null;
  }
}

// Lokale Zwischenablage → Gerät (bei Fokus und vor Strg+V).
async function pushLocalClipboard() {
  if (!current?.authorized || !ui.clipToggle.checked) return;
  const text = await readLocalClipboard();
  if (text != null && text !== current.clipLast) {
    current.clipLast = text;
    ctrl({ type: "clipboard", text });
  }
}
window.addEventListener("focus", pushLocalClipboard);

async function onRemoteClipboard(text) {
  if (!ui.clipToggle.checked) return;
  current.clipLast = text;
  try {
    await navigator.clipboard.writeText(text);
  } catch {
    // Ohne Fokus lässt der Browser das Schreiben nicht zu – beim nächsten
    // Fokus erneut versuchen.
    current.clipPending = text;
  }
}
window.addEventListener("focus", async () => {
  if (current?.clipPending) {
    try {
      await navigator.clipboard.writeText(current.clipPending);
      current.clipPending = null;
    } catch { /* weiter warten */ }
  }
});

ui.typeClip.onclick = async () => {
  let text = await readLocalClipboard();
  if (text == null) text = prompt("Text, der auf dem Gerät eingetippt werden soll:");
  if (!text) return;
  if (text.length > 2000 && !confirm(`${text.length} Zeichen eintippen?`)) return;
  ctrl({ type: "type_text", text });
  toast(`${text.length} Zeichen werden eingetippt`);
  surface().focus();
};

// ---------------------------------------------------------------- Panel, Chat

function openPanel(which) {
  ui.panel.hidden = false;
  ui.panelChat.hidden = which !== "chat";
  ui.panelFiles.hidden = which !== "files";
  ui.btnChat.classList.toggle("active", which === "chat");
  ui.btnFiles.classList.toggle("active", which === "files");
  if (which === "chat") {
    current.unread = 0;
    ui.chatBadge.hidden = true;
    ui.chatInput.focus();
  }
  if (which === "files" && !current.dir) ctrl({ type: "list_dir", path: null });
}
function closePanel() {
  ui.panel.hidden = true;
  ui.btnChat.classList.remove("active");
  ui.btnFiles.classList.remove("active");
  surface().focus();
}
const panelOpen = (which) => !ui.panel.hidden && !(which === "chat" ? ui.panelChat : ui.panelFiles).hidden;
ui.btnChat.onclick = () => (panelOpen("chat") ? closePanel() : openPanel("chat"));
ui.btnFiles.onclick = () => (panelOpen("files") ? closePanel() : openPanel("files"));
document.querySelectorAll(".close-panel").forEach((b) => (b.onclick = closePanel));

function addChat(text, mine) {
  if (ui.chatLog.querySelector(".muted")) ui.chatLog.replaceChildren();
  const div = document.createElement("div");
  div.className = mine ? "msg mine" : "msg";
  const who = document.createElement("span");
  who.className = "who";
  who.textContent = mine ? "Sie" : "Gerät";
  div.append(who, document.createTextNode(text));
  ui.chatLog.append(div);
  ui.chatLog.scrollTop = ui.chatLog.scrollHeight;
  if (!mine && !panelOpen("chat")) {
    current.unread++;
    ui.chatBadge.textContent = String(current.unread);
    ui.chatBadge.hidden = false;
    ui.btnChat.hidden = false;
    toast(`Nachricht vom Gerät: ${text}`);
  }
}

ui.chatForm.addEventListener("submit", (e) => {
  e.preventDefault();
  const text = ui.chatInput.value.trim();
  if (!text) return;
  ui.chatInput.value = "";
  ctrl({ type: "chat", text });
  addChat(text, true);
});

// ---------------------------------------------------------------- Dateien

let transferId = 1;

function transferRow(label) {
  const li = document.createElement("li");
  const name = document.createElement("div");
  name.textContent = label;
  const bar = document.createElement("progress");
  bar.max = 1;
  bar.value = 0;
  li.append(name, bar);
  ui.transfers.prepend(li);
  return {
    progress: (v) => (bar.value = v),
    done: (text) => { bar.remove(); name.textContent = text; },
    fail: (text) => { bar.remove(); name.textContent = text; name.className = "err"; },
  };
}

// Uploads nacheinander; Antworten (saved/error) kommen über den Dateikanal.
const uploadQueue = [];
const uploadWaiters = new Map();
let uploading = false;

function queueUploads(files) {
  for (const f of files) uploadQueue.push(f);
  if (!uploading) runUploads();
}

async function runUploads() {
  uploading = true;
  while (uploadQueue.length && current) {
    const file = uploadQueue.shift();
    const row = transferRow(`↑ ${file.name}`);
    try {
      const path = await uploadFile(file, row);
      row.done(`↑ ${file.name} → ${path}`);
    } catch (e) {
      row.fail(`↑ ${file.name}: ${e.message ?? e}`);
    }
  }
  uploading = false;
}

async function uploadFile(file, row) {
  const ch = current?.ch.files;
  if (ch?.readyState !== "open") throw new Error("Dateikanal nicht bereit");
  const id = transferId++;
  const result = new Promise((resolve, reject) => uploadWaiters.set(id, { resolve, reject }));
  ch.send(JSON.stringify({ type: "start", id, name: file.name, size: file.size }));

  const CHUNK = 16 * 1024;
  for (let off = 0; off < file.size; off += CHUNK) {
    if (ch.bufferedAmount > 1024 * 1024) {
      await waitDrain(ch);
    }
    if (ch.readyState !== "open") throw new Error("Verbindung unterbrochen");
    ch.send(await file.slice(off, off + CHUNK).arrayBuffer());
    row.progress(Math.min(1, (off + CHUNK) / file.size));
  }
  ch.send(JSON.stringify({ type: "end", id }));
  return result;
}

function onFileMessage(data) {
  if (typeof data !== "string") {
    // Binär: Teil des laufenden Downloads
    const d = current?.download;
    if (d) {
      d.chunks.push(data);
      d.received += data.byteLength;
      d.row.progress(d.size ? d.received / d.size : 1);
    }
    return;
  }
  const msg = JSON.parse(data);
  switch (msg.type) {
    case "start":
      current.download = { ...msg, chunks: [], received: 0, row: current.downloadRows?.[msg.id] ?? transferRow(`↓ ${msg.name}`) };
      break;
    case "end": {
      const d = current.download;
      current.download = null;
      if (!d) return;
      const url = URL.createObjectURL(new Blob(d.chunks));
      const a = document.createElement("a");
      a.href = url;
      a.download = d.name;
      a.click();
      setTimeout(() => URL.revokeObjectURL(url), 10_000);
      d.row.done(`↓ ${d.name} (${formatSize(d.received)})`);
      break;
    }
    case "saved":
      uploadWaiters.get(msg.id)?.resolve(msg.path);
      uploadWaiters.delete(msg.id);
      break;
    case "error": {
      const w = uploadWaiters.get(msg.id);
      if (w) {
        w.reject(new Error(msg.message));
        uploadWaiters.delete(msg.id);
      } else {
        current.downloadRows?.[msg.id]?.fail(`↓ ${msg.message}`);
        if (current.download?.id === msg.id) current.download = null;
      }
      break;
    }
  }
}

ui.fileInput.onchange = () => {
  queueUploads(ui.fileInput.files);
  ui.fileInput.value = "";
};
ui.drop.addEventListener("dragover", (e) => { e.preventDefault(); ui.drop.classList.add("over"); });
ui.drop.addEventListener("dragleave", () => ui.drop.classList.remove("over"));
ui.drop.addEventListener("drop", (e) => {
  e.preventDefault();
  ui.drop.classList.remove("over");
  queueUploads(e.dataTransfer.files);
});

function renderDir({ path, parent, entries }) {
  current.dir = path;
  current.dirParent = parent;
  ui.dirPath.textContent = path;
  ui.dirPath.title = path;
  ui.dirUp.disabled = !parent;
  ui.dirList.replaceChildren();
  const sep = path.includes("\\") ? "\\" : "/";
  for (const e of entries) {
    const li = document.createElement("li");
    const name = document.createElement("span");
    name.textContent = (e.is_dir ? "📁 " : "📄 ") + e.name;
    const size = document.createElement("span");
    size.className = "size";
    size.textContent = e.is_dir ? "" : formatSize(e.size);
    li.append(name, size);
    const full = path.endsWith(sep) ? path + e.name : path + sep + e.name;
    li.title = e.is_dir ? "Öffnen" : "Herunterladen";
    li.onclick = () => (e.is_dir ? ctrl({ type: "list_dir", path: full }) : download(full, e.name));
    ui.dirList.append(li);
  }
  if (!entries.length) {
    const li = document.createElement("li");
    li.className = "muted";
    li.textContent = "Leer";
    ui.dirList.append(li);
  }
}
ui.dirUp.onclick = () => current?.dirParent && ctrl({ type: "list_dir", path: current.dirParent });

function download(path, name) {
  const id = transferId++;
  current.downloadRows ??= {};
  current.downloadRows[id] = transferRow(`↓ ${name}`);
  ctrl({ type: "download", id, path });
}

// ---------------------------------------------------------------- Eingaben

function sendInput(ev) {
  const ch = current?.authorized ? current.ch.input : null;
  if (ch?.readyState === "open") ch.send(JSON.stringify(ev));
}

function sendInputFast(ev) {
  if (!current?.authorized) return;
  const fast = current.ch["input-fast"];
  const ch = fast?.readyState === "open" ? fast : current.ch.input;
  if (ch?.readyState === "open") ch.send(JSON.stringify(ev));
}

// Mauskoordinaten auf 0..1 relativ zum sichtbaren Videobild (object-fit: contain).
function normalize(e) {
  const v = e.currentTarget;
  const rect = v.getBoundingClientRect();
  const vw = (v.videoWidth ?? v.width) || rect.width;
  const vh = (v.videoHeight ?? v.height) || rect.height;
  const scale = Math.min(rect.width / vw, rect.height / vh);
  const w = vw * scale;
  const h = vh * scale;
  const left = rect.left + (rect.width - w) / 2;
  const top = rect.top + (rect.height - h) / 2;
  const clamp = (n) => Math.min(1, Math.max(0, n));
  return { x: clamp((e.clientX - left) / w), y: clamp((e.clientY - top) / h) };
}

const BUTTONS = ["left", "middle", "right", "back", "forward"];
// Gedrückte Tasten merken, um sie bei Fokusverlust loszulassen.
const pressedKeys = new Set();

// Bildfläche: <video> bei WebRTC, <canvas> beim Relay.
function surface() {
  return current?.relay ? ui.canvas : ui.video;
}

for (const el of [ui.video, ui.canvas]) {
  el.addEventListener("mousemove", (e) => {
    if (document.pointerLockElement === el) {
      if (e.movementX || e.movementY) {
        sendInputFast({ type: "mouse_move_rel", dx: e.movementX, dy: e.movementY });
      }
      return;
    }
    sendInputFast({ type: "mouse_move", ...normalize(e) });
  });
  el.addEventListener("mousedown", (e) => {
    surface().focus();
    if (document.pointerLockElement !== el) {
      sendInput({ type: "mouse_move", ...normalize(e) });
    }
    sendInput({ type: "mouse_button", button: BUTTONS[e.button] ?? "left", down: true });
    e.preventDefault();
  });
  el.addEventListener("mouseup", (e) => {
    sendInput({ type: "mouse_button", button: BUTTONS[e.button] ?? "left", down: false });
    e.preventDefault();
  });
  el.addEventListener("contextmenu", (e) => e.preventDefault());

  // Mausrad: Zeilen/Seiten in Pixel umrechnen (eine Raste ≈ 100 px).
  const WHEEL_SCALE = { 0: 1, 1: 33, 2: 800 };
  el.addEventListener("wheel", (e) => {
    const k = WHEEL_SCALE[e.deltaMode] ?? 1;
    sendInput({ type: "wheel", dx: e.deltaX * k, dy: e.deltaY * k });
    e.preventDefault();
  }, { passive: false });

  el.addEventListener("keydown", async (e) => {
    e.preventDefault();
    if (e.repeat && (e.key === "Shift" || e.key === "Control" || e.key === "Alt" || e.key === "AltGraph" || e.key === "Meta")) return;
    // Vor Strg+V die lokale Zwischenablage übertragen.
    if (!e.repeat && e.code === "KeyV" && (e.ctrlKey || e.metaKey) && ui.clipToggle.checked) {
      await pushLocalClipboard();
    }
    // Android kennt keine Tastencodes: druckbare Zeichen als Text senden,
    // damit die Tastaturbelegung des Viewers gilt.
    const printable = e.key.length === 1 && (!(e.ctrlKey || e.altKey || e.metaKey) || e.getModifierState("AltGraph"));
    if (current?.device?.os === "android" && printable) {
      sendInput({ type: "text", text: e.key });
      return;
    }
    pressedKeys.add(e.code);
    sendInput({ type: "key", code: e.code, down: true });
  });
  el.addEventListener("keyup", (e) => {
    e.preventDefault();
    if (current?.device?.os === "android" && !pressedKeys.has(e.code)) return;
    pressedKeys.delete(e.code);
    sendInput({ type: "key", code: e.code, down: false });
  });
  el.addEventListener("blur", releaseAllKeys);
}

function releaseAllKeys() {
  for (const code of pressedKeys) sendInput({ type: "key", code, down: false });
  pressedKeys.clear();
}
window.addEventListener("blur", releaseAllKeys);
document.addEventListener("visibilitychange", () => { if (document.hidden) releaseAllKeys(); });

// ---------------------------------------------------------------- Start

ui.form.addEventListener("submit", (e) => {
  e.preventDefault();
  const id = ui.deviceId.value.replace(/\D/g, "");
  if (id.length !== 9) return toast("Die Geräte-ID hat 9 Ziffern.");
  connect(id);
});
ui.refresh.onclick = () => send({ type: "list_devices" });
ui.disconnect.onclick = () => endSession("Getrennt");

// Vollbild: ganze Sitzung (Leiste bleibt sichtbar), Esc beendet es.
const fsButton = $("btn-fullscreen");
fsButton.hidden = !document.fullscreenEnabled;
fsButton.onclick = () => {
  if (document.fullscreenElement) document.exitFullscreen();
  else $("session").requestFullscreen().then(() => surface()?.focus()).catch(() => toast("Vollbild nicht möglich"));
};
document.addEventListener("fullscreenchange", () => {
  fsButton.textContent = document.fullscreenElement ? "Vollbild beenden" : "Vollbild";
});
setInterval(() => { if (!current) send({ type: "list_devices" }); }, 5000);

// Server-Einstellungen und Anmeldestatus
const serverInfo = await renderTopbar("connect").catch(() => ({}));
$("devices-card").hidden = !serverInfo.user;
if (serverInfo.force_relay) {
  ui.forceRelay.checked = true;
  ui.forceRelay.disabled = true;
}
$("relay-wrap").hidden = serverInfo.relay_enabled === false;
if (!serverInfo.user && serverInfo.require_login) {
  $("login-hint").replaceChildren("Dieser Server erlaubt Verbindungen nur mit Konto. ",
    Object.assign(document.createElement("a"), { href: "/login.html?next=/", textContent: "Jetzt anmelden" }));
  $("login-hint").hidden = false;
} else if (serverInfo.setup_needed) {
  $("login-hint").replaceChildren("Der Server ist noch nicht eingerichtet – das Einrichtungs-Token steht im Server-Log. ",
    Object.assign(document.createElement("a"), { href: "/login.html", textContent: "Zur Einrichtung" }));
  $("login-hint").hidden = false;
}
// Aus dem Adressbuch: /?connect=ID → ID vorbelegen
const preset = new URLSearchParams(location.search).get("connect");
if (preset) {
  ui.deviceId.value = formatId(preset.replace(/\D/g, ""));
  setTimeout(() => ui.password.focus(), 0);
}

connectSignaling();
