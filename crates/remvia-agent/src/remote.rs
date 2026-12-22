//! Video-Pipeline des Windows-Dienstes: Die Aufnahme läuft im Helfer in der
//! Konsolen-Sitzung ([`crate::helper`]), der Dienst reicht Bilder, Eingaben
//! und Befehle durch. Wechselt die Konsolen-Sitzung (Abmelden,
//! Benutzerwechsel), startet der Helfer in der neuen Sitzung neu; die
//! Verbindung zum Viewer bleibt bestehen.
//!
//! Das Starten des Helfers übernimmt ein [`HelperHost`] (unter Windows
//! `remvia_win`), sodass sich der Ablauf auch ohne Windows testen lässt.

use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, OnceLock,
    },
    time::{Duration, Instant},
};

use anyhow::Result;
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::{mpsc, watch},
    task::JoinHandle,
};
use tracing::{debug, info, warn};

use crate::{
    ipc::{self, FromHelper, Incoming, ToHelper},
    video::{Channels, ClipboardCommand, EncodedFrame, VideoCommand, VideoEvent, VideoSettings},
};

/// Verbindung zu einem gestarteten Helfer.
pub struct HelperConn {
    pub reader: Box<dyn AsyncRead + Send + Unpin>,
    pub writer: Box<dyn AsyncWrite + Send + Unpin>,
    /// Hält den Prozess am Leben; Verwerfen beendet ihn.
    pub guard: Box<dyn Send>,
}

#[async_trait::async_trait]
pub trait HelperHost: Send + Sync {
    /// Startet einen Helfer in der aktuellen Konsolen-Sitzung.
    async fn spawn(&self) -> Result<HelperConn>;
    /// Ändert sich, wenn der Helfer neu gestartet werden muss.
    fn changes(&self) -> watch::Receiver<u64>;
    /// `false`, solange kein Helfer gestartet werden kann (z. B. während eines
    /// Benutzerwechsels gibt es kurz keine Konsolen-Sitzung). Zählt nicht als Fehler.
    fn available(&self) -> bool {
        true
    }
    /// Strg+Alt+Entf auslösen.
    fn send_sas(&self);
}

static HOST: OnceLock<Arc<dyn HelperHost>> = OnceLock::new();

/// Dienstmodus einschalten: Bildschirmaufnahme über Helfer.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn set_host(host: Arc<dyn HelperHost>) {
    let _ = HOST.set(host);
}

pub fn host() -> Option<Arc<dyn HelperHost>> {
    HOST.get().cloned()
}

/// So oft darf der Helfer kurz hintereinander scheitern.
const MAX_FAILURES: u32 = 5;
/// Läuft er länger, zählen frühere Fehler nicht mehr.
const STABLE_AFTER: Duration = Duration::from_secs(30);

pub struct RemotePipeline {
    task: JoinHandle<()>,
}

impl Drop for RemotePipeline {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Gewünschter Zustand, der nach einem Neustart des Helfers wiederhergestellt wird.
struct Desired {
    settings: VideoSettings,
    monitor: Option<u32>,
    realtime: bool,
    clipboard: bool,
    clipboard_enabled: Option<bool>,
}

impl Desired {
    fn apply(&mut self, cmd: &VideoCommand) {
        match cmd {
            VideoCommand::SelectMonitor(i) => self.monitor = Some(*i),
            VideoCommand::SetQuality { fps, bitrate_kbps } => {
                self.settings.fps = *fps;
                self.settings.bitrate_kbps = *bitrate_kbps;
            }
            VideoCommand::SetRealtime(enabled) => self.realtime = *enabled,
            VideoCommand::SetResolution { .. } => {}
            VideoCommand::Clipboard(ClipboardCommand::Start) => self.clipboard = true,
            VideoCommand::Clipboard(ClipboardCommand::Enable(e)) => self.clipboard_enabled = Some(*e),
            VideoCommand::Clipboard(ClipboardCommand::Set(_)) => {}
        }
    }

    /// Nachrichten für einen frisch gestarteten Helfer.
    fn replay(&self) -> Vec<ToHelper> {
        let mut out = vec![ToHelper::Start { settings: self.settings }];
        if let Some(m) = self.monitor {
            out.push(ToHelper::Command(VideoCommand::SelectMonitor(m)));
        }
        if self.realtime {
            out.push(ToHelper::Command(VideoCommand::SetRealtime(true)));
        }
        if self.clipboard {
            out.push(ToHelper::Command(VideoCommand::Clipboard(ClipboardCommand::Start)));
            if let Some(e) = self.clipboard_enabled {
                out.push(ToHelper::Command(VideoCommand::Clipboard(ClipboardCommand::Enable(e))));
            }
        }
        out
    }
}

/// Kanäle der Sitzung, Befehle als asynchroner Kanal.
struct Io {
    frames: mpsc::Sender<EncodedFrame>,
    input: crate::capture::InputReceiver,
    input_open: bool,
    commands: mpsc::UnboundedReceiver<VideoCommand>,
    commands_open: bool,
    events: mpsc::UnboundedSender<VideoEvent>,
    keyframe: Arc<AtomicBool>,
}

/// Wie ein Helfer-Durchlauf endete.
enum End {
    /// Sitzung vorbei – Pipeline beenden.
    Done,
    /// Konsolen-Sitzung gewechselt – sofort neu starten.
    Switch,
    /// Helfer beendet oder gescheitert.
    Failed(String),
}

impl RemotePipeline {
    pub fn start(settings: VideoSettings, ch: Channels, host: Arc<dyn HelperHost>) -> Self {
        // Befehle kommen über einen std-Kanal; an tokio weiterreichen. Der
        // Thread endet, wenn die Sitzung den Sender verwirft.
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let commands = ch.commands;
        std::thread::Builder::new()
            .name("remvia-remote-cmd".into())
            .spawn(move || {
                while let Ok(cmd) = commands.recv() {
                    if cmd_tx.send(cmd).is_err() {
                        return;
                    }
                }
            })
            .expect("Befehls-Thread starten");
        let io = Io {
            frames: ch.frames,
            input: ch.input,
            input_open: true,
            commands: cmd_rx,
            commands_open: true,
            events: ch.events,
            keyframe: ch.keyframe,
        };
        let desired = Desired { settings, monitor: None, realtime: false, clipboard: false, clipboard_enabled: None };
        Self { task: tokio::spawn(run(io, desired, host)) }
    }
}

async fn run(mut io: Io, mut desired: Desired, host: Arc<dyn HelperHost>) {
    let mut changes = host.changes();
    let mut failures = 0u32;
    loop {
        changes.borrow_and_update();
        if !host.available() {
            if !idle(&mut io, &mut desired, &mut changes, Duration::from_secs(1)).await {
                return;
            }
            continue;
        }
        let started = Instant::now();
        let end = match host.spawn().await {
            Ok(conn) => {
                debug!("Helfer gestartet");
                session(conn, &mut io, &mut desired, &host, &mut changes).await
            }
            Err(e) => End::Failed(format!("Helfer konnte nicht gestartet werden: {e:#}")),
        };
        match end {
            End::Done => return,
            End::Switch => {
                info!("Konsolen-Sitzung gewechselt – starte Helfer neu");
                failures = 0;
                continue;
            }
            End::Failed(msg) => {
                if started.elapsed() > STABLE_AFTER {
                    failures = 0;
                }
                failures += 1;
                warn!("{msg} ({failures}/{MAX_FAILURES})");
                if failures >= MAX_FAILURES {
                    let _ = io.events.send(VideoEvent::Failed(msg));
                    return;
                }
            }
        }
        if !idle(&mut io, &mut desired, &mut changes, Duration::from_secs(1)).await {
            return;
        }
    }
}

/// Wartet höchstens `dur` oder bis sich die Konsole ändert; übernimmt
/// währenddessen Befehle und verwirft Eingaben. `false`: Sitzung vorbei.
async fn idle(io: &mut Io, desired: &mut Desired, changes: &mut watch::Receiver<u64>, dur: Duration) -> bool {
    let wait = tokio::time::sleep(dur);
    tokio::pin!(wait);
    loop {
        tokio::select! {
            _ = &mut wait => return true,
            r = changes.changed() => return r.is_ok(),
            cmd = io.commands.recv(), if io.commands_open => match cmd {
                Some(c) => desired.apply(&c),
                None => io.commands_open = false,
            },
            ev = io.input.recv(), if io.input_open => {
                if ev.is_none() {
                    io.input_open = false;
                }
            }
            _ = io.frames.closed() => return false,
        }
    }
}

/// Ein Durchlauf mit einem Helfer.
async fn session(
    conn: HelperConn,
    io: &mut Io,
    desired: &mut Desired,
    host: &Arc<dyn HelperHost>,
    changes: &mut watch::Receiver<u64>,
) -> End {
    let HelperConn { mut reader, mut writer, guard } = conn;
    // Lesen ist nicht abbruchsicher → eigene Task.
    let (in_tx, mut in_rx) = mpsc::channel::<Incoming<FromHelper>>(8);
    let reader_task = tokio::spawn(async move {
        loop {
            match ipc::read::<_, FromHelper>(&mut reader).await {
                Ok(Some(msg)) => {
                    if in_tx.send(msg).await.is_err() {
                        return None;
                    }
                }
                Ok(None) => return None,
                Err(e) => return Some(e.to_string()),
            }
        }
    });
    let end = drive(&mut writer, &mut in_rx, io, desired, host, changes).await;
    reader_task.abort();
    drop(guard);
    end
}

async fn drive(
    writer: &mut (dyn AsyncWrite + Send + Unpin),
    in_rx: &mut mpsc::Receiver<Incoming<FromHelper>>,
    io: &mut Io,
    desired: &mut Desired,
    host: &Arc<dyn HelperHost>,
    changes: &mut watch::Receiver<u64>,
) -> End {
    let mut w = writer;
    for msg in desired.replay() {
        if let Err(e) = ipc::write_message(&mut w, &msg).await {
            return End::Failed(format!("Helfer nicht erreichbar: {e}"));
        }
    }
    let mut tick = tokio::time::interval(Duration::from_millis(50));
    loop {
        let out: Option<ToHelper> = tokio::select! {
            msg = in_rx.recv() => match msg {
                Some(Incoming::Frame(f)) => match io.frames.try_send(f) {
                    Ok(()) => None,
                    // Netz zu langsam: Bild verworfen, nächstes als Schlüsselbild.
                    Err(mpsc::error::TrySendError::Full(_)) => Some(ToHelper::Keyframe),
                    Err(mpsc::error::TrySendError::Closed(_)) => return End::Done,
                },
                Some(Incoming::Message(FromHelper::Sas)) => {
                    host.send_sas();
                    None
                }
                Some(Incoming::Message(FromHelper::Event(ev))) => {
                    match &ev {
                        VideoEvent::Failed(msg) => return End::Failed(format!("Helfer: {msg}")),
                        VideoEvent::MonitorChanged(i) => desired.monitor = Some(*i),
                        _ => {}
                    }
                    if io.events.send(ev).is_err() {
                        return End::Done;
                    }
                    None
                }
                None => return End::Failed("Helfer beendet".into()),
            },
            cmd = io.commands.recv(), if io.commands_open => match cmd {
                Some(c) => {
                    desired.apply(&c);
                    Some(ToHelper::Command(c))
                }
                None => {
                    io.commands_open = false;
                    None
                }
            },
            ev = io.input.recv(), if io.input_open => match ev {
                Some(ev) => Some(ToHelper::Input(ev)),
                None => {
                    io.input_open = false;
                    None
                }
            },
            _ = tick.tick() => io.keyframe.swap(false, Ordering::Relaxed).then_some(ToHelper::Keyframe),
            r = changes.changed() => {
                if r.is_err() {
                    return End::Done;
                }
                return End::Switch;
            }
            _ = io.frames.closed() => return End::Done,
        };
        if let Some(msg) = out {
            if let Err(e) = ipc::write_message(&mut w, &msg).await {
                return End::Failed(format!("Helfer nicht erreichbar: {e}"));
            }
        }
    }
}

#[cfg(all(test, not(target_os = "android")))]
mod tests {
    use std::sync::atomic::AtomicU32;

    use remvia_proto::InputEvent;

    use super::*;
    use crate::video::SourceKind;

    struct AbortOnDrop(JoinHandle<()>);
    impl Drop for AbortOnDrop {
        fn drop(&mut self) {
            self.0.abort();
        }
    }

    /// Startet den Helfer in einer Task, verbunden über eine Duplex-Pipe.
    struct TestHost {
        spawns: AtomicU32,
        sas: AtomicU32,
        changes: watch::Sender<u64>,
        /// Helfer endet sofort (simuliert Absturz).
        broken: bool,
    }

    impl TestHost {
        fn new(broken: bool) -> Arc<Self> {
            Arc::new(Self { spawns: AtomicU32::new(0), sas: AtomicU32::new(0), changes: watch::channel(0).0, broken })
        }
    }

    #[async_trait::async_trait]
    impl HelperHost for TestHost {
        async fn spawn(&self) -> Result<HelperConn> {
            self.spawns.fetch_add(1, Ordering::SeqCst);
            let (a, b) = tokio::io::duplex(1 << 20);
            let (ar, aw) = tokio::io::split(a);
            let (br, bw) = tokio::io::split(b);
            let task = if self.broken {
                drop((br, bw));
                tokio::spawn(async {})
            } else {
                tokio::spawn(async move {
                    let _ = crate::helper::serve(br, bw, crate::helper::Options { sas: true }).await;
                })
            };
            Ok(HelperConn { reader: Box::new(ar), writer: Box::new(aw), guard: Box::new(AbortOnDrop(task)) })
        }

        fn changes(&self) -> watch::Receiver<u64> {
            self.changes.subscribe()
        }

        fn send_sas(&self) {
            self.sas.fetch_add(1, Ordering::SeqCst);
        }
    }

    struct Viewer {
        frames: mpsc::Receiver<EncodedFrame>,
        input: mpsc::UnboundedSender<InputEvent>,
        _commands: std::sync::mpsc::Sender<VideoCommand>,
        events: mpsc::UnboundedReceiver<VideoEvent>,
        pipeline: RemotePipeline,
    }

    fn start(host: Arc<TestHost>) -> Viewer {
        let settings =
            VideoSettings { source: SourceKind::TestPattern, fps: 30, bitrate_kbps: 1000, max_width: 0, control: true, codec: remvia_proto::VideoCodec::Vp8 };
        let (frames_tx, frames) = mpsc::channel(4);
        let (input, input_rx) = mpsc::unbounded_channel();
        let (commands, cmd_rx) = std::sync::mpsc::channel();
        let (ev_tx, events) = mpsc::unbounded_channel();
        let ch = Channels {
            frames: frames_tx,
            input: input_rx,
            commands: cmd_rx,
            events: ev_tx,
            keyframe: Arc::new(AtomicBool::new(false)),
        };
        Viewer { frames, input, _commands: commands, events, pipeline: RemotePipeline::start(settings, ch, host) }
    }

    async fn ready(v: &mut Viewer) {
        loop {
            match tokio::time::timeout(Duration::from_secs(10), v.events.recv()).await {
                Ok(Some(VideoEvent::Ready { .. })) => return,
                Ok(Some(_)) => continue,
                other => panic!("Ready erwartet, kam: {:?}", other.map(|e| e.map(|e| format!("{e:?}")))),
            }
        }
    }

    async fn until(f: impl Fn() -> bool) {
        for _ in 0..100 {
            if f() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("Bedingung nicht erfüllt");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn bilder_sas_und_neustart_bei_sitzungswechsel() {
        let host = TestHost::new(false);
        let mut v = start(host.clone());
        ready(&mut v).await;
        assert!(tokio::time::timeout(Duration::from_secs(5), v.frames.recv()).await.unwrap().is_some());

        for (code, down) in [("ControlLeft", true), ("AltLeft", true), ("Delete", true), ("Delete", false)] {
            v.input.send(InputEvent::Key { code: code.into(), down }).unwrap();
        }
        until(|| host.sas.load(Ordering::SeqCst) == 1).await;

        host.changes.send_modify(|g| *g += 1);
        ready(&mut v).await;
        assert_eq!(host.spawns.load(Ordering::SeqCst), 2);
        assert!(tokio::time::timeout(Duration::from_secs(5), v.frames.recv()).await.unwrap().is_some());
        drop(v.pipeline);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn gibt_nach_wiederholtem_absturz_auf() {
        let host = TestHost::new(true);
        let mut v = start(host.clone());
        let ev = tokio::time::timeout(Duration::from_secs(15), v.events.recv()).await.unwrap();
        assert!(matches!(ev, Some(VideoEvent::Failed(_))));
        assert_eq!(host.spawns.load(Ordering::SeqCst), MAX_FAILURES);
    }
}
