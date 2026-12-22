//! Viewer-Sitzung für die App: Verbindung über [`remvia_client::net`],
//! Anmeldung (Kennwort, gemerkter Schlüssel oder Bestätigung am Gerät),
//! Dekodierung und Ausgabe der Bilder an einen [`FrameSink`].
//!
//! Ereignisse an die App (`t` = Typ):
//! - `status` `{text}`, `started` `{hostname, os}`, `secure` `{code, how}`
//! - `auth` `{state, message?, password, confirm}` mit `state` =
//!   `password` (Kennwort nötig), `confirming`, `checking`, `done`
//! - `saved_key` `{salt, iterations, key}`: zum Merken für dieses Gerät
//! - `control` `{msg}`: übrige [`AgentControl`]-Nachrichten
//! - `video_size` `{width, height}`, `closed` `{reason}`
//!
//! Befehle der App:
//! - `password` `{password}`, `confirm`
//! - `control` `{msg}` ([`ViewerControl`]), `input` `{ev}` ([`InputEvent`])
//! - `close`

use std::{
    collections::VecDeque,
    sync::{mpsc as stdmpsc, Arc, Condvar, Mutex},
    time::Duration,
};

use bytes::Bytes;
use remvia_client::{
    decode::{Rgba, VideoDecoder},
    net::{self, NetCmd, NetEvent},
};
use remvia_core::auth::{derive_key, password_response, security_code};
use remvia_proto::{auth_message, AgentControl, InputEvent, ViewerControl};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tracing::warn;

/// Ziel für dekodierte Bilder (Android: Surface).
pub trait FrameSink: Send {
    fn show(&mut self, img: &Rgba);
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SavedKey {
    pub salt: String,
    pub iterations: u32,
    /// Abgeleiteter PBKDF2-Schlüssel (hex), nie das Kennwort.
    pub key: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct OpenParams {
    /// Server (`https://…`, `wss://…`) oder Gerät im LAN (`ws://ip:port`).
    pub server: String,
    #[serde(default)]
    pub token: Option<String>,
    pub device_id: String,
    #[serde(default)]
    pub relay: bool,
    #[serde(default)]
    pub viewer_name: String,
    #[serde(default)]
    pub saved_key: Option<SavedKey>,
    /// Kennwort für die erste Anmeldung (sonst gemerkter Schlüssel oder
    /// Bestätigung am Gerät).
    #[serde(default)]
    pub password: Option<String>,
}

/// ws(s)://… aus einer http(s)-Adresse.
pub fn ws_base(server: &str) -> String {
    let s = server.trim().trim_end_matches('/');
    if let Some(r) = s.strip_prefix("https://") {
        format!("wss://{r}")
    } else if let Some(r) = s.strip_prefix("http://") {
        format!("ws://{r}")
    } else {
        s.to_string()
    }
}

/// Warteschlange der Ereignisse für die App.
#[derive(Default)]
struct Queue {
    items: Mutex<VecDeque<String>>,
    ready: Condvar,
}

impl Queue {
    fn push(&self, v: Value) {
        let mut q = self.items.lock().unwrap();
        if q.len() > 1024 {
            q.pop_front();
        }
        q.push_back(v.to_string());
        self.ready.notify_one();
    }

    fn pop(&self, timeout: Duration) -> Option<String> {
        let q = self.items.lock().unwrap();
        let (mut q, _) = self.ready.wait_timeout_while(q, timeout, |q| q.is_empty()).unwrap();
        q.pop_front()
    }
}

struct Challenge {
    nonce: String,
    salt: Option<String>,
    iterations: u32,
    password: bool,
    confirm: bool,
    unattended: bool,
}

#[derive(Default)]
struct State {
    challenge: Option<Challenge>,
    /// (Agent, Viewer)
    fingerprints: Option<(String, String)>,
    saved_key: Option<SavedKey>,
    /// Schlüssel der laufenden Anmeldung (wird bei Erfolg gemeldet).
    pending: Option<SavedKey>,
    viewer_name: String,
    authed: bool,
    password: Option<String>,
}

struct Shared {
    queue: Queue,
    state: Mutex<State>,
    sink: Mutex<Option<Box<dyn FrameSink>>>,
    /// Letztes Bild, um eine neue Surface sofort zu füllen.
    last: Mutex<Option<Rgba>>,
    cmds: net::Handle,
}

impl Shared {
    fn ctrl(&self, msg: &ViewerControl) {
        if let Ok(t) = serde_json::to_string(msg) {
            let _ = self.cmds.cmds.send(NetCmd::Control(t));
        }
    }

    fn auth_event(&self, state: &str, message: Option<String>) {
        let st = self.state.lock().unwrap();
        let (password, confirm) = st.challenge.as_ref().map_or((false, false), |c| (c.password, c.confirm));
        self.queue.push(json!({ "t": "auth", "state": state, "message": message, "password": password, "confirm": confirm }));
    }

    /// Antwort mit einem abgeleiteten Schlüssel senden.
    fn send_key(&self, salt: &str, iterations: u32, key: [u8; 32]) {
        let mut st = self.state.lock().unwrap();
        let (Some(c), Some((a, v))) = (&st.challenge, &st.fingerprints) else { return };
        let response = password_response(&key, &auth_message(&c.nonce, a, v));
        st.pending = Some(SavedKey { salt: salt.into(), iterations, key: hex::encode(key) });
        let viewer_name = Some(st.viewer_name.clone());
        drop(st);
        self.ctrl(&ViewerControl::AuthPassword { response, viewer_name });
        self.auth_event("checking", None);
    }

    /// Schlüssel aus dem Kennwort ableiten (dauert) und senden.
    fn start_password(self: &Arc<Self>, password: String) {
        let (salt, iterations) = {
            let st = self.state.lock().unwrap();
            let Some(c) = &st.challenge else { return };
            (c.salt.clone().unwrap_or_default(), c.iterations)
        };
        self.auth_event("checking", None);
        let sh = self.clone();
        std::thread::spawn(move || match derive_key(&password, &salt, iterations) {
            Ok(key) => sh.send_key(&salt, iterations, key),
            Err(e) => sh.auth_event("password", Some(format!("{e:#}"))),
        });
    }

    fn begin_auth(self: &Arc<Self>) {
        let mut st = self.state.lock().unwrap();
        let Some(c) = &st.challenge else { return };
        if c.password {
            let salt = c.salt.clone().unwrap_or_default();
            if let Some(k) = st.saved_key.as_ref().filter(|k| k.salt == salt && k.iterations == c.iterations) {
                if let Some(key) = hex::decode(&k.key).ok().and_then(|b| <[u8; 32]>::try_from(b).ok()) {
                    let iterations = c.iterations;
                    drop(st);
                    return self.send_key(&salt, iterations, key);
                }
            }
            if let Some(pw) = st.password.take() {
                drop(st);
                return self.start_password(pw);
            }
        }
        let Some(c) = &st.challenge else { return };
        // Mit dauerhaftem Kennwort erst nach dem Kennwort fragen.
        let (confirm, name) = (c.confirm && !(c.password && c.unattended), st.viewer_name.clone());
        drop(st);
        if confirm {
            self.ctrl(&ViewerControl::AuthConfirm { viewer_name: name });
            self.auth_event("confirming", None);
        } else {
            self.auth_event("password", None);
        }
    }

    fn on_control(self: &Arc<Self>, msg: AgentControl) {
        match msg {
            AgentControl::AuthChallenge { nonce, salt, iterations, password, confirm, unattended } => {
                self.state.lock().unwrap().challenge = Some(Challenge { nonce, salt, iterations, password, confirm, unattended });
                self.begin_auth();
            }
            AgentControl::AuthResult { ok: true, .. } => {
                let pending = {
                    let mut st = self.state.lock().unwrap();
                    st.authed = true;
                    st.pending.take()
                };
                if let Some(k) = pending {
                    self.queue.push(json!({ "t": "saved_key", "salt": k.salt, "iterations": k.iterations, "key": k.key }));
                }
                self.auth_event("done", None);
            }
            AgentControl::AuthResult { ok: false, message } => {
                let can_pw = {
                    let mut st = self.state.lock().unwrap();
                    // Gemerkter Schlüssel passt nicht mehr → nicht erneut versuchen.
                    if st.pending.take().is_some() {
                        st.saved_key = None;
                    }
                    st.challenge.as_ref().is_some_and(|c| c.password)
                };
                if can_pw {
                    self.auth_event("password", message);
                } else {
                    let reason = message.unwrap_or_else(|| "Zugriff verweigert".into());
                    self.queue.push(json!({ "t": "closed", "reason": reason }));
                }
            }
            other => self.queue.push(json!({ "t": "control", "msg": other })),
        }
    }
}

pub struct Viewer {
    shared: Arc<Shared>,
}

impl Viewer {
    pub fn open(params: OpenParams) -> Self {
        let (ev_tx, ev_rx) = stdmpsc::channel::<NetEvent>();
        let handle = net::start(
            net::Params {
                server: ws_base(&params.server),
                token: params.token.clone().filter(|t| !t.is_empty()),
                device_id: params.device_id.chars().filter(char::is_ascii_digit).collect(),
                relay: params.relay,
            },
            ev_tx,
            Arc::new(|| {}),
        );
        let viewer_name = if params.viewer_name.trim().is_empty() { "Techniker".into() } else { params.viewer_name.clone() };
        let shared = Arc::new(Shared {
            queue: Queue::default(),
            state: Mutex::new(State {
                saved_key: params.saved_key,
                viewer_name,
                password: params.password.filter(|p| !p.is_empty()),
                ..Default::default()
            }),
            sink: Mutex::new(None),
            last: Mutex::new(None),
            cmds: handle,
        });

        let (video_tx, video_rx) = stdmpsc::sync_channel::<(remvia_proto::VideoCodec, Bytes, bool)>(8);
        {
            let shared = shared.clone();
            std::thread::Builder::new()
                .name("remvia-decode".into())
                .spawn(move || decode_loop(video_rx, shared))
                .expect("Decoder-Thread");
        }
        {
            let shared = shared.clone();
            std::thread::Builder::new()
                .name("remvia-viewer".into())
                .spawn(move || event_loop(ev_rx, video_tx, shared))
                .expect("Viewer-Thread");
        }
        Self { shared }
    }

    pub fn poll(&self, timeout: Duration) -> Option<String> {
        self.shared.queue.pop(timeout)
    }

    /// Befehl der App (JSON).
    pub fn send(&self, json: &str) {
        let Ok(v) = serde_json::from_str::<Value>(json) else {
            return warn!("Ungültiger Befehl: {json}");
        };
        let sh = &self.shared;
        match v.get("t").and_then(Value::as_str).unwrap_or("") {
            "password" => {
                let pw = v.get("password").and_then(Value::as_str).unwrap_or("").to_string();
                sh.start_password(pw);
            }
            "confirm" => {
                let name = sh.state.lock().unwrap().viewer_name.clone();
                sh.ctrl(&ViewerControl::AuthConfirm { viewer_name: name });
                sh.auth_event("confirming", None);
            }
            "control" => {
                if let Some(msg) = v.get("msg").and_then(|m| serde_json::from_value::<ViewerControl>(m.clone()).ok()) {
                    sh.ctrl(&msg);
                }
            }
            "input" => {
                if !sh.state.lock().unwrap().authed {
                    return;
                }
                if let Some(ev) = v.get("ev").and_then(|m| serde_json::from_value::<InputEvent>(m.clone()).ok()) {
                    if let Ok(t) = serde_json::to_string(&ev) {
                        let _ = sh.cmds.cmds.send(NetCmd::Input(t));
                    }
                }
            }
            "close" => {
                let _ = sh.cmds.cmds.send(NetCmd::Close);
            }
            other => warn!("Unbekannter Befehl: {other}"),
        }
    }

    /// Neues Ausgabeziel (oder keins); zeigt sofort das letzte Bild.
    pub fn set_sink(&self, sink: Option<Box<dyn FrameSink>>) {
        let mut guard = self.shared.sink.lock().unwrap();
        *guard = sink;
        if let (Some(s), Some(img)) = (guard.as_mut(), self.shared.last.lock().unwrap().as_ref()) {
            s.show(img);
        }
    }
}

impl Viewer {
    /// Verbindung trennen und die Surface freigeben.
    pub fn close(&self) {
        let _ = self.shared.cmds.cmds.send(NetCmd::Close);
        *self.shared.sink.lock().unwrap() = None;
    }
}

impl Drop for Viewer {
    fn drop(&mut self) {
        self.close();
    }
}

fn event_loop(rx: stdmpsc::Receiver<NetEvent>, video: stdmpsc::SyncSender<(remvia_proto::VideoCodec, Bytes, bool)>, sh: Arc<Shared>) {
    while let Ok(ev) = rx.recv() {
        match ev {
            NetEvent::Status(text) => sh.queue.push(json!({ "t": "status", "text": text })),
            NetEvent::Started { hostname, os } => sh.queue.push(json!({ "t": "started", "hostname": hostname, "os": os })),
            NetEvent::Secure { agent_fp, viewer_fp, how } => {
                let code = security_code(&agent_fp, &viewer_fp);
                sh.state.lock().unwrap().fingerprints = Some((agent_fp, viewer_fp));
                sh.queue.push(json!({ "t": "secure", "code": code, "how": how }));
            }
            NetEvent::Control(msg) => sh.on_control(msg),
            NetEvent::Video { codec, data, keyframe } => {
                if video.try_send((codec, data, keyframe)).is_err() {
                    let _ = sh.cmds.cmds.send(NetCmd::KeyframeRequest);
                }
            }
            // Dateiübertragung bietet die App (noch) nicht an.
            NetEvent::FileText(_) | NetEvent::FileData(_) | NetEvent::Audio(_) => {}
            NetEvent::Closed(reason) => {
                sh.queue.push(json!({ "t": "closed", "reason": reason }));
                break;
            }
        }
    }
}

fn decode_loop(rx: stdmpsc::Receiver<(remvia_proto::VideoCodec, Bytes, bool)>, sh: Arc<Shared>) {
    let mut dec: Option<VideoDecoder> = None;
    let mut need_key = true;
    let mut size = (0, 0);
    while let Ok((codec, data, key)) = rx.recv() {
        if dec.as_ref().is_none_or(|d| d.codec() != codec) {
            match VideoDecoder::new(codec) {
                Ok(d) => {
                    dec = Some(d);
                    need_key = true;
                }
                Err(e) => {
                    sh.queue.push(json!({ "t": "closed", "reason": format!("Decoder: {e:#}") }));
                    return;
                }
            }
        }
        if need_key && !key {
            let _ = sh.cmds.cmds.send(NetCmd::KeyframeRequest);
            continue;
        }
        match dec.as_mut().unwrap().decode(&data) {
            Ok(Some(img)) => {
                need_key = false;
                if (img.width, img.height) != size {
                    size = (img.width, img.height);
                    sh.queue.push(json!({ "t": "video_size", "width": img.width, "height": img.height }));
                }
                if let Some(s) = sh.sink.lock().unwrap().as_mut() {
                    s.show(&img);
                }
                *sh.last.lock().unwrap() = Some(img);
            }
            Ok(None) => {}
            Err(_) => {
                need_key = true;
                let _ = sh.cmds.cmds.send(NetCmd::KeyframeRequest);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ws_base_converts() {
        assert_eq!(ws_base("https://remote.example.org/"), "wss://remote.example.org");
        assert_eq!(ws_base("http://10.0.0.2:8080"), "ws://10.0.0.2:8080");
        assert_eq!(ws_base("ws://192.168.1.5:21118"), "ws://192.168.1.5:21118");
    }

    #[test]
    fn open_params_defaults() {
        let p: OpenParams = serde_json::from_str(r#"{"server":"https://x","device_id":"123 456 789"}"#).unwrap();
        assert!(!p.relay && p.token.is_none() && p.saved_key.is_none());
    }
}
