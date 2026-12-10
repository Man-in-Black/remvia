//! Zustand des Servers: verbundene Agents und laufende Sitzungen.

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
};

use remvia_proto::{
    DeviceId, DeviceInfo, IceServer, ServerToAgent, ServerToViewer, SessionId,
};
use bytes::Bytes;
use tokio::sync::mpsc::{self, UnboundedSender};
use tracing::info;
use uuid::Uuid;

/// Kennung einer einzelnen WebSocket-Verbindung.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ConnId(Uuid);

impl ConnId {
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

pub fn is_valid_device_id(id: &str) -> bool {
    id.len() == 9 && id.bytes().all(|b| b.is_ascii_digit())
}

/// Sendewege zu einer WebSocket-Verbindung: JSON-Nachrichten und
/// Relay-Binärrahmen (begrenzt, damit ein langsamer Empfänger den Sender
/// bremst statt den Speicher zu füllen).
pub struct Peer<T> {
    pub json: UnboundedSender<T>,
    pub bin: mpsc::Sender<Bytes>,
}

impl<T> Clone for Peer<T> {
    fn clone(&self) -> Self {
        Self { json: self.json.clone(), bin: self.bin.clone() }
    }
}

impl<T> Peer<T> {
    pub fn send(&self, msg: T) {
        let _ = self.json.send(msg);
    }
}

struct AgentEntry {
    conn: ConnId,
    info: DeviceInfo,
    peer: Peer<ServerToAgent>,
    /// Trennt die Verbindung (z. B. wenn ein Admin das Gerät vergisst).
    kick: Arc<tokio::sync::Notify>,
}

struct Session {
    device_id: DeviceId,
    agent_conn: ConnId,
    agent: Peer<ServerToAgent>,
    viewer_conn: ConnId,
    viewer: Peer<ServerToViewer>,
}

#[derive(Default)]
struct State {
    agents: HashMap<DeviceId, AgentEntry>,
    sessions: HashMap<SessionId, Session>,
}

#[derive(Default)]
pub struct Hub {
    state: Mutex<State>,
}

impl Hub {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().expect("Hub-Mutex vergiftet")
    }

    /// Registriert einen Agent. Eine ältere Verbindung mit derselben
    /// Geräte-ID wird ersetzt (z. B. nach einem Reconnect).
    pub fn register_agent(&self, conn: ConnId, info: DeviceInfo, peer: Peer<ServerToAgent>, kick: Arc<tokio::sync::Notify>) {
        let mut st = self.lock();
        let device_id = info.device_id.clone();
        if let Some(old) = st.agents.insert(device_id.clone(), AgentEntry { conn, info, peer, kick }) {
            old.kick.notify_one();
            close_sessions_where(&mut st, |s| s.agent_conn == old.conn, "Agent neu verbunden");
        }
    }

    /// Trennt den Agent mit dieser Geräte-ID.
    pub fn disconnect_agent(&self, device_id: &str) {
        let st = self.lock();
        if let Some(a) = st.agents.get(device_id) {
            a.kick.notify_one();
        }
    }

    pub fn online_ids(&self) -> HashSet<String> {
        self.lock().agents.keys().cloned().collect()
    }

    pub fn device_info(&self, device_id: &str) -> Option<DeviceInfo> {
        self.lock().agents.get(device_id).map(|a| a.info.clone())
    }

    pub fn remove_agent(&self, conn: ConnId) {
        let mut st = self.lock();
        st.agents.retain(|id, a| {
            if a.conn == conn {
                info!("Agent getrennt: {id}");
                false
            } else {
                true
            }
        });
        close_sessions_where(&mut st, |s| s.agent_conn == conn, "Agent getrennt");
    }

    pub fn remove_viewer(&self, conn: ConnId) {
        let mut st = self.lock();
        close_sessions_where(&mut st, |s| s.viewer_conn == conn, "Viewer getrennt");
    }

    pub fn start_session(
        &self,
        viewer_conn: ConnId,
        device_id: &str,
        viewer: Peer<ServerToViewer>,
        relay_key: Option<String>,
        ice_servers: Vec<IceServer>,
    ) -> Result<SessionId, String> {
        let mut st = self.lock();
        let agent = st
            .agents
            .get(device_id)
            .ok_or_else(|| format!("Gerät {device_id} ist nicht online"))?;

        let session_id: SessionId = Uuid::new_v4().to_string();
        let session = Session {
            device_id: device_id.to_string(),
            agent_conn: agent.conn,
            agent: agent.peer.clone(),
            viewer_conn,
            viewer,
        };
        let device = agent.info.clone();

        session.viewer.send(ServerToViewer::SessionStarted {
            session_id: session_id.clone(),
            device,
            ice_servers: ice_servers.clone(),
        });
        let relay = relay_key.is_some();
        session.agent.send(ServerToAgent::SessionRequest {
            session_id: session_id.clone(),
            ice_servers,
            relay_key,
        });
        info!(
            "Sitzung {session_id} gestartet (Gerät {device_id}, {})",
            if relay { "Relay" } else { "WebRTC" }
        );
        st.sessions.insert(session_id.clone(), session);
        Ok(session_id)
    }

    /// Leitet eine Nachricht des Agents an den Viewer der Sitzung weiter –
    /// aber nur, wenn die Sitzung wirklich zu dieser Agent-Verbindung gehört.
    pub fn agent_to_viewer(
        &self,
        agent_conn: ConnId,
        session_id: &str,
        make: impl FnOnce(SessionId) -> ServerToViewer,
    ) {
        let st = self.lock();
        if let Some(s) = st.sessions.get(session_id) {
            if s.agent_conn == agent_conn {
                s.viewer.send(make(session_id.to_string()));
            }
        }
    }

    /// Ziel für einen Relay-Rahmen des Agents (nur eigene Sitzungen).
    pub fn relay_target_for_agent(&self, agent_conn: ConnId, session_id: &str) -> Option<mpsc::Sender<Bytes>> {
        let st = self.lock();
        st.sessions
            .get(session_id)
            .filter(|s| s.agent_conn == agent_conn)
            .map(|s| s.viewer.bin.clone())
    }

    /// Ziel für einen Relay-Rahmen des Viewers (nur eigene Sitzungen).
    pub fn relay_target_for_viewer(&self, viewer_conn: ConnId, session_id: &str) -> Option<mpsc::Sender<Bytes>> {
        let st = self.lock();
        st.sessions
            .get(session_id)
            .filter(|s| s.viewer_conn == viewer_conn)
            .map(|s| s.agent.bin.clone())
    }

    /// Gegenstück zu [`Hub::agent_to_viewer`].
    pub fn viewer_to_agent(
        &self,
        viewer_conn: ConnId,
        session_id: &str,
        make: impl FnOnce(SessionId) -> ServerToAgent,
    ) {
        let st = self.lock();
        if let Some(s) = st.sessions.get(session_id) {
            if s.viewer_conn == viewer_conn {
                s.agent.send(make(session_id.to_string()));
            }
        }
    }

    pub fn close_session_by_agent(&self, agent_conn: ConnId, session_id: &str, reason: &str) {
        let mut st = self.lock();
        let owned = st
            .sessions
            .get(session_id)
            .is_some_and(|s| s.agent_conn == agent_conn);
        if owned {
            if let Some(s) = st.sessions.remove(session_id) {
                notify_closed(session_id, &s, reason);
            }
        }
    }

    pub fn close_session_by_viewer(&self, viewer_conn: ConnId, session_id: &str, reason: &str) {
        let mut st = self.lock();
        let owned = st
            .sessions
            .get(session_id)
            .is_some_and(|s| s.viewer_conn == viewer_conn);
        if owned {
            if let Some(s) = st.sessions.remove(session_id) {
                notify_closed(session_id, &s, reason);
            }
        }
    }
}

fn close_sessions_where(st: &mut State, pred: impl Fn(&Session) -> bool, reason: &str) {
    let ids: Vec<SessionId> = st
        .sessions
        .iter()
        .filter(|(_, s)| pred(s))
        .map(|(id, _)| id.clone())
        .collect();
    for id in ids {
        if let Some(s) = st.sessions.remove(&id) {
            notify_closed(&id, &s, reason);
        }
    }
}

fn notify_closed(session_id: &str, s: &Session, reason: &str) {
    info!("Sitzung {session_id} beendet (Gerät {}): {reason}", s.device_id);
    s.viewer.send(ServerToViewer::SessionClosed {
        session_id: session_id.to_string(),
        reason: reason.to_string(),
    });
    s.agent.send(ServerToAgent::SessionClosed {
        session_id: session_id.to_string(),
        reason: reason.to_string(),
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use remvia_proto::Os;
    use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver};

    fn peer<T>() -> (Peer<T>, UnboundedReceiver<T>, mpsc::Receiver<Bytes>) {
        let (json, rx) = unbounded_channel();
        let (bin, brx) = mpsc::channel(8);
        (Peer { json, bin }, rx, brx)
    }

    fn device(id: &str) -> DeviceInfo {
        DeviceInfo {
            device_id: id.into(),
            hostname: "test".into(),
            os: Os::Linux,
            agent_version: "0".into(),
        }
    }

    #[test]
    fn device_id_validation() {
        assert!(is_valid_device_id("123456789"));
        assert!(!is_valid_device_id("12345678"));
        assert!(!is_valid_device_id("12345678a"));
    }

    #[test]
    fn session_flow_and_isolation() {
        let hub = Hub::new();
        let (atx, mut arx, mut abin) = peer();
        let (vtx, mut vrx, mut vbin) = peer();
        let agent = ConnId::new();
        let viewer = ConnId::new();
        let intruder = ConnId::new();

        hub.register_agent(agent, device("123456789"), atx, Default::default());
        let sid = hub.start_session(viewer, "123456789", vtx, None, vec![]).unwrap();
        assert!(matches!(vrx.try_recv(), Ok(ServerToViewer::SessionStarted { .. })));
        assert!(matches!(arx.try_recv(), Ok(ServerToAgent::SessionRequest { .. })));

        // Fremde Verbindung darf nichts in die Sitzung schicken.
        hub.viewer_to_agent(intruder, &sid, |sid| ServerToAgent::Answer { session_id: sid, sdp: "x".into() });
        assert!(arx.try_recv().is_err());

        hub.viewer_to_agent(viewer, &sid, |sid| ServerToAgent::Answer { session_id: sid, sdp: "x".into() });
        assert!(matches!(arx.try_recv(), Ok(ServerToAgent::Answer { .. })));

        // Relay-Rahmen nur innerhalb der eigenen Sitzung.
        assert!(hub.relay_target_for_viewer(intruder, &sid).is_none());
        assert!(hub.relay_target_for_agent(intruder, &sid).is_none());
        hub.relay_target_for_viewer(viewer, &sid).unwrap().try_send(Bytes::from_static(b"v")).unwrap();
        hub.relay_target_for_agent(agent, &sid).unwrap().try_send(Bytes::from_static(b"a")).unwrap();
        assert_eq!(abin.try_recv().unwrap(), Bytes::from_static(b"v"));
        assert_eq!(vbin.try_recv().unwrap(), Bytes::from_static(b"a"));

        hub.remove_agent(agent);
        assert!(matches!(vrx.try_recv(), Ok(ServerToViewer::SessionClosed { .. })));
        assert!(hub.online_ids().is_empty());
    }

    #[test]
    fn unknown_device_is_rejected() {
        let hub = Hub::new();
        let (vtx, _vrx, _vbin) = peer();
        assert!(hub.start_session(ConnId::new(), "999999999", vtx, None, vec![]).is_err());
    }
}
