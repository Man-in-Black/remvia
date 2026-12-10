//! Zustand des Servers: verbundene Agents und laufende Sitzungen.

use std::{collections::HashMap, sync::Mutex};

use remvia_proto::{
    DeviceId, DeviceInfo, IceServer, ServerToAgent, ServerToViewer, SessionId,
};
use tokio::sync::mpsc::UnboundedSender;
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

struct AgentEntry {
    conn: ConnId,
    info: DeviceInfo,
    tx: UnboundedSender<ServerToAgent>,
}

struct Session {
    device_id: DeviceId,
    agent_conn: ConnId,
    agent_tx: UnboundedSender<ServerToAgent>,
    viewer_conn: ConnId,
    viewer_tx: UnboundedSender<ServerToViewer>,
}

#[derive(Default)]
struct State {
    agents: HashMap<DeviceId, AgentEntry>,
    sessions: HashMap<SessionId, Session>,
}

pub struct Hub {
    ice_servers: Vec<IceServer>,
    state: Mutex<State>,
}

impl Hub {
    pub fn new(ice_servers: Vec<IceServer>) -> Self {
        Self {
            ice_servers,
            state: Mutex::new(State::default()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().expect("Hub-Mutex vergiftet")
    }

    /// Registriert einen Agent. Eine ältere Verbindung mit derselben
    /// Geräte-ID wird ersetzt (z. B. nach einem Reconnect).
    pub fn register_agent(&self, conn: ConnId, info: DeviceInfo, tx: UnboundedSender<ServerToAgent>) {
        let mut st = self.lock();
        let device_id = info.device_id.clone();
        if let Some(old) = st.agents.insert(device_id.clone(), AgentEntry { conn, info, tx }) {
            close_sessions_where(&mut st, |s| s.agent_conn == old.conn, "Agent neu verbunden");
        }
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

    pub fn list_devices(&self) -> Vec<DeviceInfo> {
        let st = self.lock();
        let mut devices: Vec<_> = st.agents.values().map(|a| a.info.clone()).collect();
        devices.sort_by(|a, b| a.hostname.cmp(&b.hostname));
        devices
    }

    pub fn start_session(
        &self,
        viewer_conn: ConnId,
        device_id: &str,
        viewer_tx: UnboundedSender<ServerToViewer>,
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
            agent_tx: agent.tx.clone(),
            viewer_conn,
            viewer_tx: viewer_tx.clone(),
        };
        let device = agent.info.clone();

        let _ = viewer_tx.send(ServerToViewer::SessionStarted {
            session_id: session_id.clone(),
            device,
            ice_servers: self.ice_servers.clone(),
        });
        let _ = session.agent_tx.send(ServerToAgent::SessionRequest {
            session_id: session_id.clone(),
            ice_servers: self.ice_servers.clone(),
        });
        info!("Sitzung {session_id} gestartet (Gerät {device_id})");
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
                let _ = s.viewer_tx.send(make(session_id.to_string()));
            }
        }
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
                let _ = s.agent_tx.send(make(session_id.to_string()));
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
    let _ = s.viewer_tx.send(ServerToViewer::SessionClosed {
        session_id: session_id.to_string(),
        reason: reason.to_string(),
    });
    let _ = s.agent_tx.send(ServerToAgent::SessionClosed {
        session_id: session_id.to_string(),
        reason: reason.to_string(),
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use remvia_proto::Os;
    use tokio::sync::mpsc::unbounded_channel;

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
        let hub = Hub::new(vec![]);
        let (atx, mut arx) = unbounded_channel();
        let (vtx, mut vrx) = unbounded_channel();
        let agent = ConnId::new();
        let viewer = ConnId::new();
        let intruder = ConnId::new();

        hub.register_agent(agent, device("123456789"), atx);
        let sid = hub.start_session(viewer, "123456789", vtx).unwrap();
        assert!(matches!(vrx.try_recv(), Ok(ServerToViewer::SessionStarted { .. })));
        assert!(matches!(arx.try_recv(), Ok(ServerToAgent::SessionRequest { .. })));

        // Fremde Verbindung darf nichts in die Sitzung schicken.
        hub.viewer_to_agent(intruder, &sid, |sid| ServerToAgent::Answer { session_id: sid, sdp: "x".into() });
        assert!(arx.try_recv().is_err());

        hub.viewer_to_agent(viewer, &sid, |sid| ServerToAgent::Answer { session_id: sid, sdp: "x".into() });
        assert!(matches!(arx.try_recv(), Ok(ServerToAgent::Answer { .. })));

        hub.remove_agent(agent);
        assert!(matches!(vrx.try_recv(), Ok(ServerToViewer::SessionClosed { .. })));
        assert!(hub.list_devices().is_empty());
    }

    #[test]
    fn unknown_device_is_rejected() {
        let hub = Hub::new(vec![]);
        let (vtx, _vrx) = unbounded_channel();
        assert!(hub.start_session(ConnId::new(), "999999999", vtx).is_err());
    }
}
