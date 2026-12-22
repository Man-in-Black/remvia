//! Eine Sitzung mit einem Viewer, per WebRTC oder Relay.
//!
//! Ablauf:
//! 1. WebRTC: PeerConnection mit Video-Track und drei DataChannels (`input`,
//!    `control`, `files`) aufbauen, Offer senden.
//!    Relay: ECDH-Schlüssel tauschen, Rahmen laufen verschlüsselt über den
//!    Signaling-WebSocket ([`remvia_core::relay`]).
//! 2. Sobald der Steuerkanal offen ist: `auth_challenge` senden.
//! 3. Viewer meldet sich per Kennwort (dauerhaft oder Einmal-Kennwort) oder
//!    per Bestätigung am Gerät an. Erst danach startet die Bildschirmaufnahme
//!    und Eingaben werden ausgeführt.
//!
//! Alle Ereignisse einer Sitzung laufen durch einen Akteur ([`Actor`]).

use std::{
    collections::BTreeMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, OnceLock,
    },
    time::{Duration, Instant},
};

use anyhow::{anyhow, Context, Result};
use bytes::BytesMut;
use remvia_core::relay::{kind, KeyPair, Opener, Role};
use remvia_proto::{
    sdp_fingerprint, ActiveSession, AgentControl, AgentToServer, FileMessage, IceCandidate,
    IceServer, InputEvent, SessionId, ViewerControl, CONTROL_CHANNEL, FILE_CHANNEL, INPUT_CHANNEL,
    INPUT_UNRELIABLE_CHANNEL,
};
use rtc::data_channel::RTCDataChannelInit;
use rtc::interceptor::{Interceptor, Packet, Registry, Slot, StreamInfo, TaggedPacket};
use rtc::media_stream::MediaStreamTrack;
use rtc::peer_connection::configuration::interceptor_registry::register_default_interceptors;
use rtc::peer_connection::configuration::media_engine::{
    MediaEngine, MIME_TYPE_H264, MIME_TYPE_OPUS, MIME_TYPE_VP8,
};
use rtc::peer_connection::configuration::RTCConfigurationBuilder;
use rtc::peer_connection::sdp::RTCSessionDescription;
use rtc::peer_connection::transport::RTCIceServer;
use rtc::rtcp::payload_feedbacks::{
    full_intra_request::FullIntraRequest, picture_loss_indication::PictureLossIndication,
};
use rtc::rtp_transceiver::rtp_sender::{
    RTCPFeedback, RTCRtpCodec, RTCRtpCodecParameters, RTCRtpCodingParameters,
    RTCRtpEncodingParameters, RtpCodecKind,
};
use rtc::sansio::Protocol;
use rtc::shared::error::Error as RtcError;
use tokio::sync::{mpsc, watch};
use tracing::{debug, info, warn};
use webrtc::data_channel::{DataChannel, DataChannelEvent};
use webrtc::media_stream::track_local::static_sample::TrackLocalStaticSample;
use webrtc::media_stream::track_local::TrackLocal;
use webrtc::peer_connection::{
    PeerConnection, PeerConnectionBuilder, PeerConnectionEventHandler, RTCIceCandidateInit,
    RTCPeerConnectionIceEvent, RTCPeerConnectionState,
};

use crate::{
    access::{Access, Method},
    audio::AudioPipeline,
    auth::{random_bytes, security_code},
    clipboard::ClipboardSync,
    files::{self, Upload},
    link::{send_control, send_file_msg, DynLink, RelayLink, RelayOut, WebRtcLink},
    ui::{self, UiEvent},
    video::{ClipboardCommand, Channels, EncodedFrame, VideoCommand, VideoEvent, VideoPipeline, VideoSettings},
};

/// Zwischenablage: hier im Prozess oder (Windows-Dienst) im Helfer in der
/// Konsolen-Sitzung, angesprochen über die Video-Pipeline.
enum Clipboard {
    Local(ClipboardSync),
    Remote(std::sync::mpsc::Sender<VideoCommand>),
}

impl Clipboard {
    fn set_enabled(&self, enabled: bool) {
        match self {
            Self::Local(cb) => cb.set_enabled(enabled),
            Self::Remote(tx) => {
                let _ = tx.send(VideoCommand::Clipboard(ClipboardCommand::Enable(enabled)));
            }
        }
    }

    fn set(&self, text: String) {
        match self {
            Self::Local(cb) => cb.set(text),
            Self::Remote(tx) => {
                let _ = tx.send(VideoCommand::Clipboard(ClipboardCommand::Set(text)));
            }
        }
    }
}

const VP8_PAYLOAD_TYPE: u8 = 96;
const H264_PAYLOAD_TYPE: u8 = 102;
const OPUS_PAYLOAD_TYPE: u8 = 111;
const MAX_AUTH_ATTEMPTS: u32 = 3;
const CONFIRM_TIMEOUT: Duration = Duration::from_secs(60);
/// Ohne Anmeldung wird die Sitzung nach dieser Zeit beendet.
const AUTH_DEADLINE: Duration = Duration::from_secs(120);

pub struct Session {
    id: SessionId,
    events: mpsc::UnboundedSender<Ev>,
    kind: Kind,
}

enum Kind {
    WebRtc { pc: Arc<dyn PeerConnection> },
    Relay(Box<RelayIn>),
}

/// Empfangsseite einer Relay-Sitzung.
struct RelayIn {
    opener: std::sync::Mutex<Opener>,
    gate: InputGate,
    keyframe: Arc<AtomicBool>,
}

/// Eingaben nur weiterreichen, wenn angemeldet und Steuerung erlaubt.
#[derive(Clone)]
struct InputGate {
    authorized: Arc<AtomicBool>,
    control: bool,
    tx: mpsc::UnboundedSender<InputEvent>,
}

impl InputGate {
    fn pass(&self, data: &[u8]) {
        if !self.control || !self.authorized.load(Ordering::Relaxed) {
            return;
        }
        match serde_json::from_slice::<InputEvent>(data) {
            Ok(ev) => {
                let _ = self.tx.send(ev);
            }
            Err(e) => warn!("Ungültiges Eingabe-Event: {e}"),
        }
    }
}

/// Alle Ereignisse, die der Sitzungs-Akteur verarbeitet.
enum Ev {
    Connected,
    Ended(String),
    ViewerFingerprint(String),
    ControlOpen,
    Control(ViewerControl),
    FileText(FileMessage),
    FileData(BytesMut),
    Video(VideoEvent),
    LocalClipboard(String),
    Ui(UiEvent),
    Confirmed(Result<bool>),
}

struct Handler {
    session_id: SessionId,
    signal_tx: mpsc::UnboundedSender<AgentToServer>,
    events: mpsc::UnboundedSender<Ev>,
}

#[async_trait::async_trait]
impl PeerConnectionEventHandler for Handler {
    async fn on_ice_candidate(&self, event: RTCPeerConnectionIceEvent) {
        match event.candidate.to_json() {
            Ok(init) => {
                let _ = self.signal_tx.send(AgentToServer::IceCandidate {
                    session_id: self.session_id.clone(),
                    candidate: IceCandidate {
                        candidate: init.candidate,
                        sdp_mid: init.sdp_mid,
                        sdp_mline_index: init.sdp_mline_index,
                    },
                });
            }
            Err(e) => warn!("ICE-Kandidat nicht serialisierbar: {e}"),
        }
    }

    async fn on_connection_state_change(&self, state: RTCPeerConnectionState) {
        info!("Sitzung {}: WebRTC {state}", short(&self.session_id));
        let ev = match state {
            RTCPeerConnectionState::Connected => Ev::Connected,
            RTCPeerConnectionState::Failed => Ev::Ended("WebRTC-Verbindung fehlgeschlagen".into()),
            RTCPeerConnectionState::Closed => Ev::Ended("WebRTC-Verbindung geschlossen".into()),
            _ => return,
        };
        let _ = self.events.send(ev);
    }
}

fn short(id: &str) -> &str {
    &id[..id.len().min(8)]
}

/// Beobachtet eingehendes RTCP und fordert bei PLI/FIR sofort ein neues
/// Schlüsselbild an, damit sich das Bild nach Paketverlust rasch erholt.
struct PliInterceptor {
    keyframe: Arc<AtomicBool>,
    read_queue: std::collections::VecDeque<TaggedPacket>,
    write_queue: std::collections::VecDeque<TaggedPacket>,
}

impl PliInterceptor {
    fn new(keyframe: Arc<AtomicBool>) -> Self {
        Self {
            keyframe,
            read_queue: std::collections::VecDeque::new(),
            write_queue: std::collections::VecDeque::new(),
        }
    }
}

impl Protocol<TaggedPacket, TaggedPacket, ()> for PliInterceptor {
    type Rout = TaggedPacket;
    type Wout = TaggedPacket;
    type Eout = ();
    type Error = RtcError;
    type Time = Instant;

    fn handle_read(&mut self, msg: TaggedPacket) -> std::result::Result<(), Self::Error> {
        if let Packet::Rtcp(packets) = &msg.message.packet {
            for pkt in packets {
                if pkt.as_any().is::<PictureLossIndication>() || pkt.as_any().is::<FullIntraRequest>() {
                    debug!("RTCP PLI/FIR empfangen – Schlüsselbild angefordert");
                    self.keyframe.store(true, Ordering::Relaxed);
                    break;
                }
            }
        }
        self.read_queue.push_back(msg);
        Ok(())
    }

    fn poll_read(&mut self) -> Option<Self::Rout> {
        self.read_queue.pop_front()
    }

    fn handle_write(&mut self, msg: TaggedPacket) -> std::result::Result<(), Self::Error> {
        self.write_queue.push_back(msg);
        Ok(())
    }

    fn poll_write(&mut self) -> Option<Self::Wout> {
        self.write_queue.pop_front()
    }
}

impl Interceptor for PliInterceptor {
    fn bind_local_stream(&mut self, _info: &StreamInfo) {}
    fn unbind_local_stream(&mut self, _info: &StreamInfo) {}
    fn bind_remote_stream(&mut self, _info: &StreamInfo) {}
    fn unbind_remote_stream(&mut self, _info: &StreamInfo) {}
}

/// Gemeinsame Startparameter.
pub struct Params {
    pub session_id: SessionId,
    pub video: VideoSettings,
    pub access: Arc<Access>,
    pub signal_tx: mpsc::UnboundedSender<AgentToServer>,
}

impl Session {
    /// WebRTC: baut die PeerConnection auf und schickt das Offer an den Server.
    pub async fn start_webrtc(p: Params, ice_servers: Vec<IceServer>) -> Result<Self> {
        let runtime = webrtc::runtime::default_runtime().context("keine Async-Runtime")?;

        let video_codec = match p.video.codec {
            remvia_proto::VideoCodec::H264 => RTCRtpCodecParameters {
                rtp_codec: RTCRtpCodec {
                    mime_type: MIME_TYPE_H264.to_owned(),
                    clock_rate: 90000,
                    channels: 0,
                    sdp_fmtp_line: "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f".to_owned(),
                    rtcp_feedback: vec![
                        RTCPFeedback { typ: "nack".into(), parameter: String::new() },
                        RTCPFeedback { typ: "nack".into(), parameter: "pli".into() },
                    ],
                },
                payload_type: H264_PAYLOAD_TYPE,
            },
            remvia_proto::VideoCodec::Vp8 => RTCRtpCodecParameters {
                rtp_codec: RTCRtpCodec {
                    mime_type: MIME_TYPE_VP8.to_owned(),
                    clock_rate: 90000,
                    channels: 0,
                    sdp_fmtp_line: String::new(),
                    rtcp_feedback: vec![
                        RTCPFeedback { typ: "nack".into(), parameter: String::new() },
                        RTCPFeedback { typ: "nack".into(), parameter: "pli".into() },
                    ],
                },
                payload_type: VP8_PAYLOAD_TYPE,
            },
        };
        let audio_codec = RTCRtpCodecParameters {
            rtp_codec: RTCRtpCodec {
                mime_type: MIME_TYPE_OPUS.to_owned(),
                clock_rate: 48000,
                channels: 2,
                sdp_fmtp_line: "minptime=10;useinbandfec=1".to_owned(),
                rtcp_feedback: vec![],
            },
            payload_type: OPUS_PAYLOAD_TYPE,
        };
        let mut media = MediaEngine::default();
        media.register_codec(video_codec.clone(), RtpCodecKind::Video)?;
        media.register_codec(audio_codec.clone(), RtpCodecKind::Audio)?;
        let keyframe = Arc::new(AtomicBool::new(false));
        let registry = register_default_interceptors(Registry::new(), &mut media)?
            .with(Slot::from(12_500), PliInterceptor::new(keyframe.clone()));

        let config = RTCConfigurationBuilder::new()
            .with_ice_servers(
                ice_servers
                    .into_iter()
                    .map(|s| RTCIceServer {
                        urls: s.urls,
                        username: s.username.unwrap_or_default(),
                        credential: s.credential.unwrap_or_default(),
                    })
                    .collect(),
            )
            .build();

        let (ev_tx, ev_rx) = mpsc::unbounded_channel();
        let handler = Arc::new(Handler {
            session_id: p.session_id.clone(),
            signal_tx: p.signal_tx.clone(),
            events: ev_tx.clone(),
        });

        let pc = PeerConnectionBuilder::new()
            .with_configuration(config)
            .with_media_engine(media)
            .with_interceptor_registry(registry)
            .with_handler(handler)
            .with_runtime(runtime)
            .with_udp_addrs(vec!["0.0.0.0:0".to_string()])
            // Flusskontrolle für Datei-Downloads
            .with_data_channel_send_buffer_limit(4 * 1024 * 1024)
            .build()
            .await?;
        let pc: Arc<dyn PeerConnection> = Arc::new(pc);

        // Video-Track
        let ssrc = u32::from_le_bytes(random_bytes::<4>());
        let track = Arc::new(TrackLocalStaticSample::new(
            Instant::now(),
            MediaStreamTrack::new(
                "remvia".to_string(),
                "screen".to_string(),
                "screen".to_string(),
                RtpCodecKind::Video,
                vec![RTCRtpEncodingParameters {
                    rtp_coding_parameters: RTCRtpCodingParameters {
                        ssrc: Some(ssrc),
                        ..Default::default()
                    },
                    codec: video_codec.rtp_codec.clone(),
                    ..Default::default()
                }],
            ),
        )?);
        let sender = pc.add_track(Arc::clone(&track) as Arc<dyn TrackLocal>).await?;

        // Audio-Track (Opus, 48 kHz Stereo; wird erst bei Aktivierung durch den Viewer bespielt)
        let audio_ssrc = u32::from_le_bytes(random_bytes::<4>());
        let audio_track = Arc::new(TrackLocalStaticSample::new(
            Instant::now(),
            MediaStreamTrack::new(
                "remvia".to_string(),
                "audio".to_string(),
                "audio".to_string(),
                RtpCodecKind::Audio,
                vec![RTCRtpEncodingParameters {
                    rtp_coding_parameters: RTCRtpCodingParameters {
                        ssrc: Some(audio_ssrc),
                        ..Default::default()
                    },
                    codec: audio_codec.rtp_codec.clone(),
                    ..Default::default()
                }],
            ),
        )?);
        let audio_sender = pc.add_track(Arc::clone(&audio_track) as Arc<dyn TrackLocal>).await?;

        // DataChannels
        let input_dc = pc.create_data_channel(INPUT_CHANNEL, None).await?;
        let input_fast_dc = pc
            .create_data_channel(
                INPUT_UNRELIABLE_CHANNEL,
                Some(RTCDataChannelInit {
                    ordered: false,
                    max_retransmits: Some(0),
                    ..Default::default()
                }),
            )
            .await?;
        let control_dc = pc.create_data_channel(CONTROL_CHANNEL, None).await?;
        let files_dc = pc.create_data_channel(FILE_CHANNEL, None).await?;

        let (input_tx, input_rx) = mpsc::unbounded_channel::<InputEvent>();
        let gate = InputGate {
            authorized: Arc::new(AtomicBool::new(false)),
            control: p.video.control,
            tx: input_tx,
        };
        tokio::spawn(input_reader(input_dc, gate.clone()));
        tokio::spawn(input_reader(input_fast_dc, gate.clone()));
        tokio::spawn(control_reader(control_dc.clone(), ev_tx.clone()));
        tokio::spawn(files_reader(files_dc.clone(), ev_tx.clone()));

        // Offer erstellen und senden
        let offer = pc.create_offer(None).await?;
        pc.set_local_description(offer).await?;
        let local = pc
            .local_description()
            .await
            .ok_or_else(|| anyhow!("keine lokale Beschreibung"))?;
        let agent_fp = sdp_fingerprint(&local.sdp).ok_or_else(|| anyhow!("SDP ohne Fingerabdruck"))?;
        p.signal_tx.send(AgentToServer::Offer {
            session_id: p.session_id.clone(),
            sdp: local.sdp.clone(),
        })?;

        let link: DynLink = Arc::new(WebRtcLink {
            control_dc,
            files_dc,
            track,
            sender,
            audio_track,
            audio_sender,
        });
        let id = p.session_id.clone();
        Actor::spawn(p, link, gate, input_rx, keyframe, agent_fp, None, ev_tx.clone(), ev_rx);
        Ok(Self { id, events: ev_tx, kind: Kind::WebRtc { pc } })
    }

    /// Relay: Schlüsseltausch und verschlüsselte Rahmen über den
    /// Signaling-WebSocket.
    pub fn start_relay(p: Params, viewer_key: &str, out: RelayOut) -> Result<Self> {
        let keys = KeyPair::generate();
        let agent_fp = keys.fingerprint();
        let agent_key = keys.public_b64();
        let ch = keys.finish(Role::Agent, viewer_key)?;
        let viewer_fp = ch.peer_fingerprint.clone();

        let (ev_tx, ev_rx) = mpsc::unbounded_channel();
        let (input_tx, input_rx) = mpsc::unbounded_channel::<InputEvent>();
        let gate = InputGate {
            authorized: Arc::new(AtomicBool::new(false)),
            control: p.video.control,
            tx: input_tx,
        };
        let keyframe = Arc::new(AtomicBool::new(false));
        let link: DynLink = Arc::new(RelayLink::new(
            p.session_id.clone(),
            ch.sealer,
            out,
            keyframe.clone(),
            p.video.codec,
        ));

        p.signal_tx.send(AgentToServer::RelayAccept {
            session_id: p.session_id.clone(),
            key: agent_key,
        })?;
        info!("Sitzung {}: Relay über den Server", short(&p.session_id));

        let id = p.session_id.clone();
        let relay_in = RelayIn {
            opener: std::sync::Mutex::new(ch.opener),
            gate: gate.clone(),
            keyframe: keyframe.clone(),
        };
        Actor::spawn(p, link, gate, input_rx, keyframe, agent_fp, Some(viewer_fp), ev_tx.clone(), ev_rx);
        // Beim Relay ist der „Kanal“ sofort offen.
        let _ = ev_tx.send(Ev::ControlOpen);
        Ok(Self { id, events: ev_tx, kind: Kind::Relay(Box::new(relay_in)) })
    }

    /// Ein Relay-Rahmen vom Viewer (ohne Sitzungs-ID).
    pub fn relay_in(&self, frame: &[u8]) {
        let Kind::Relay(r) = &self.kind else { return };
        let opened = r.opener.lock().expect("Relay-Mutex").open(frame);
        let (k, data) = match opened {
            Ok(x) => x,
            Err(e) => {
                warn!("Sitzung {}: {e:#}", short(&self.id));
                let _ = self.events.send(Ev::Ended("Relay-Rahmen ungültig".into()));
                return;
            }
        };
        let ev = match k {
            kind::INPUT => return r.gate.pass(&data),
            kind::KEYFRAME_REQUEST => {
                r.keyframe.store(true, Ordering::Relaxed);
                return;
            }
            kind::CONTROL => match serde_json::from_slice::<ViewerControl>(&data) {
                Ok(m) => Ev::Control(m),
                Err(e) => return warn!("Ungültige Steuer-Nachricht: {e}"),
            },
            kind::FILE_TEXT => match serde_json::from_slice::<FileMessage>(&data) {
                Ok(m) => Ev::FileText(m),
                Err(e) => return warn!("Ungültige Datei-Nachricht: {e}"),
            },
            kind::FILE_DATA => Ev::FileData(BytesMut::from(&data[..])),
            other => return debug!("Unbekannter Relay-Rahmen {other}"),
        };
        let _ = self.events.send(ev);
    }

    pub async fn set_answer(&self, sdp: String) -> Result<()> {
        let Kind::WebRtc { pc } = &self.kind else { return Ok(()) };
        if let Some(fp) = sdp_fingerprint(&sdp) {
            let _ = self.events.send(Ev::ViewerFingerprint(fp));
        }
        pc.set_remote_description(RTCSessionDescription::answer(sdp)?).await?;
        Ok(())
    }

    pub async fn add_ice_candidate(&self, c: IceCandidate) -> Result<()> {
        let Kind::WebRtc { pc } = &self.kind else { return Ok(()) };
        pc.add_ice_candidate(RTCIceCandidateInit {
            candidate: c.candidate,
            sdp_mid: c.sdp_mid,
            sdp_mline_index: c.sdp_mline_index,
            ..Default::default()
        })
        .await?;
        Ok(())
    }

    pub async fn close(&self) {
        info!("Sitzung {} wird geschlossen", short(&self.id));
        let _ = self.events.send(Ev::Ended("geschlossen".into()));
        if let Kind::WebRtc { pc } = &self.kind {
            if let Err(e) = pc.close().await {
                debug!("Fehler beim Schließen: {e}");
            }
        }
    }
}

// ------------------------------------------------------------------ Kanal-Leser

async fn input_reader(dc: Arc<dyn DataChannel>, gate: InputGate) {
    loop {
        match dc.poll().await {
            Some(DataChannelEvent::OnMessage(msg)) => gate.pass(&msg.data),
            Some(DataChannelEvent::OnClose) | None => break,
            _ => {}
        }
    }
}

async fn control_reader(dc: Arc<dyn DataChannel>, events: mpsc::UnboundedSender<Ev>) {
    loop {
        let ev = match dc.poll().await {
            Some(DataChannelEvent::OnOpen) => Ev::ControlOpen,
            Some(DataChannelEvent::OnMessage(msg)) => match serde_json::from_slice::<ViewerControl>(&msg.data) {
                Ok(m) => Ev::Control(m),
                Err(e) => {
                    warn!("Ungültige Steuer-Nachricht: {e}");
                    continue;
                }
            },
            Some(DataChannelEvent::OnClose) | None => break,
            _ => continue,
        };
        if events.send(ev).is_err() {
            break;
        }
    }
}

async fn files_reader(dc: Arc<dyn DataChannel>, events: mpsc::UnboundedSender<Ev>) {
    loop {
        let ev = match dc.poll().await {
            Some(DataChannelEvent::OnMessage(msg)) if msg.is_string => {
                match serde_json::from_slice::<FileMessage>(&msg.data) {
                    Ok(m) => Ev::FileText(m),
                    Err(e) => {
                        warn!("Ungültige Datei-Nachricht: {e}");
                        continue;
                    }
                }
            }
            Some(DataChannelEvent::OnMessage(msg)) => Ev::FileData(msg.data),
            Some(DataChannelEvent::OnClose) | None => break,
            _ => continue,
        };
        if events.send(ev).is_err() {
            break;
        }
    }
}

// ------------------------------------------------------------------ Akteur

struct Actor {
    id: SessionId,
    access: Arc<Access>,
    video: VideoSettings,
    signal_tx: mpsc::UnboundedSender<AgentToServer>,
    events: mpsc::UnboundedSender<Ev>,
    link: DynLink,
    /// Video-Pipeline soll ein Schlüsselbild erzeugen.
    keyframe: Arc<AtomicBool>,

    authorized: Arc<AtomicBool>,
    input_tx: mpsc::UnboundedSender<InputEvent>,
    input_rx: Option<crate::capture::InputReceiver>,

    agent_fp: String,
    viewer_fp: Option<String>,
    nonce: String,
    attempts: u32,
    /// Offener Bestätigungsdialog am Gerät.
    confirm_task: Option<tokio::task::JoinHandle<()>>,
    method: Option<Method>,
    viewer_name: String,

    pipeline: Option<VideoPipeline>,
    audio: Option<AudioPipeline>,
    video_cmd: Option<std::sync::mpsc::Sender<VideoCommand>>,
    clipboard: Option<Clipboard>,
    window: Option<ui::Window>,
    upload: Option<Upload>,
    ended: bool,
}

impl Actor {
    #[allow(clippy::too_many_arguments)]
    fn spawn(
        p: Params,
        link: DynLink,
        gate: InputGate,
        input_rx: crate::capture::InputReceiver,
        keyframe: Arc<AtomicBool>,
        agent_fp: String,
        viewer_fp: Option<String>,
        events: mpsc::UnboundedSender<Ev>,
        ev_rx: mpsc::UnboundedReceiver<Ev>,
    ) {
        let actor = Actor {
            id: p.session_id,
            access: p.access,
            video: p.video,
            signal_tx: p.signal_tx,
            events,
            link,
            keyframe,
            authorized: gate.authorized,
            input_tx: gate.tx,
            input_rx: Some(input_rx),
            agent_fp,
            viewer_fp,
            nonce: hex::encode(random_bytes::<16>()),
            attempts: 0,
            confirm_task: None,
            method: None,
            viewer_name: "Techniker".into(),
            pipeline: None,
            audio: None,
            video_cmd: None,
            clipboard: None,
            window: None,
            upload: None,
            ended: false,
        };
        tokio::spawn(actor.run(ev_rx));
    }

    async fn run(mut self, mut rx: mpsc::UnboundedReceiver<Ev>) {
        let deadline = tokio::time::sleep(AUTH_DEADLINE);
        tokio::pin!(deadline);

        loop {
            let ev = tokio::select! {
                ev = rx.recv() => match ev { Some(ev) => ev, None => break },
                _ = &mut deadline, if !self.is_authorized() => {
                    self.end("Zeit für die Anmeldung abgelaufen").await;
                    continue;
                }
            };
            if let Err(e) = self.handle(ev).await {
                warn!("Sitzung {}: {e:#}", short(&self.id));
            }
            if self.ended {
                break;
            }
        }
        self.cleanup().await;
    }

    fn is_authorized(&self) -> bool {
        self.authorized.load(Ordering::Relaxed)
    }

    async fn ctrl(&self, msg: &AgentControl) {
        if let Err(e) = send_control(self.link.as_ref(), msg).await {
            debug!("Steuerkanal: {e}");
        }
    }

    /// Beendet die Sitzung (Server informieren; der Haupt-Loop schließt die
    /// PeerConnection).
    async fn end(&mut self, reason: &str) {
        if self.ended {
            return;
        }
        self.ended = true;
        let _ = self.signal_tx.send(AgentToServer::SessionClosed {
            session_id: self.id.clone(),
            reason: reason.to_string(),
        });
    }

    async fn cleanup(&mut self) {
        unregister_active(&self.id);
        self.cancel_confirm();
        self.pipeline = None;
        self.clipboard = None;
        if let Some(up) = self.upload.take() {
            up.abort().await;
        }
        if let Some(w) = self.window.take() {
            w.close().await;
        }
        if self.method.is_some() {
            // Einmal-Kennwort gilt nur für eine Sitzung.
            self.access.rotate_otp();
            info!("Sitzung {} beendet", short(&self.id));
        }
    }

    async fn handle(&mut self, ev: Ev) -> Result<()> {
        match ev {
            Ev::Connected => {}
            Ev::Ended(reason) => {
                debug!("Sitzung {} endet: {reason}", short(&self.id));
                self.ended = true;
            }
            Ev::ViewerFingerprint(fp) => self.viewer_fp = Some(fp),
            Ev::ControlOpen => self.send_challenge().await,
            Ev::Control(msg) => self.on_control(msg).await?,
            Ev::Confirmed(res) => self.on_confirmed(res).await,
            Ev::Video(ev) => self.on_video(ev).await,
            Ev::LocalClipboard(text) => self.ctrl(&AgentControl::Clipboard { text }).await,
            Ev::Ui(ev) => self.on_ui(ev).await,
            Ev::FileText(msg) => self.on_file_text(msg).await,
            Ev::FileData(data) => self.on_file_data(data).await,
        }
        Ok(())
    }

    // -------------------------------------------------------------- Anmeldung

    async fn send_challenge(&mut self) {
        let password = self.access.password_possible();
        let confirm = self.access.confirm_possible();
        if !password && !confirm {
            self.ctrl(&AgentControl::AuthResult {
                ok: false,
                message: Some("Auf diesem Gerät ist kein Zugang eingerichtet".into()),
            })
            .await;
            self.end("Kein Zugang eingerichtet").await;
            return;
        }
        self.ctrl(&AgentControl::AuthChallenge {
            nonce: self.nonce.clone(),
            salt: password.then(|| self.access.salt_hex()),
            iterations: self.access.iterations(),
            password,
            confirm,
            unattended: self.access.has_password(),
        })
        .await;
    }

    fn viewer_fp(&self) -> Result<&str> {
        self.viewer_fp
            .as_deref()
            .ok_or_else(|| anyhow!("Fingerabdruck des Viewers fehlt"))
    }

    async fn on_control(&mut self, msg: ViewerControl) -> Result<()> {
        // Vor der Anmeldung sind nur Anmelde-Nachrichten erlaubt.
        if !self.is_authorized() {
            match msg {
                ViewerControl::AuthPassword { response, viewer_name } => {
                    if let Some(name) = viewer_name {
                        self.set_viewer_name(&name);
                    }
                    self.on_password(&response).await?
                }
                ViewerControl::AuthConfirm { viewer_name } => self.on_confirm_request(viewer_name).await?,
                _ => debug!("Nachricht vor der Anmeldung ignoriert"),
            }
            return Ok(());
        }

        let cfg = self.access.config();
        match msg {
            ViewerControl::AuthPassword { .. } | ViewerControl::AuthConfirm { .. } => {}
            ViewerControl::SelectMonitor { index } => {
                if let Some(tx) = &self.video_cmd {
                    let _ = tx.send(VideoCommand::SelectMonitor(index));
                }
            }
            ViewerControl::SetQuality { fps, bitrate_kbps } => {
                if let Some(tx) = &self.video_cmd {
                    let _ = tx.send(VideoCommand::SetQuality {
                        fps: fps.clamp(1, 60),
                        bitrate_kbps: bitrate_kbps.clamp(200, 30_000),
                    });
                }
            }
            ViewerControl::SetRealtime { enabled } => {
                info!(
                    "Sitzung {}: Echtzeit-Modus {}",
                    short(&self.id),
                    if enabled { "aktiviert" } else { "deaktiviert" }
                );
                if let Some(tx) = &self.video_cmd {
                    let _ = tx.send(VideoCommand::SetRealtime(enabled));
                }
            }
            ViewerControl::SetAudio { enabled } => {
                if enabled {
                    if self.audio.is_none() {
                        let (tx, rx) = mpsc::channel(16);
                        match AudioPipeline::start(tx) {
                            Ok(pipe) => {
                                if let Err(e) = self.link.start_audio(rx).await {
                                    warn!("Audio-Track starten fehlgeschlagen: {e:#}");
                                    self.ctrl(&AgentControl::Error {
                                        message: format!("Audio nicht verfügbar: {e}"),
                                    })
                                    .await;
                                } else {
                                    self.audio = Some(pipe);
                                }
                            }
                            Err(e) => {
                                warn!("Audio-Aufnahme fehlgeschlagen: {e:#}");
                                self.ctrl(&AgentControl::Error {
                                    message: format!("Audio nicht verfügbar: {e}"),
                                })
                                .await;
                            }
                        }
                    }
                } else {
                    self.audio = None;
                }
            }
            ViewerControl::SetResolution { width, height, virtual_display } => {
                if let Some(tx) = &self.video_cmd {
                    let _ = tx.send(VideoCommand::SetResolution { width, height, virtual_display });
                }
            }
            ViewerControl::SetClipboardSync { enabled } => {
                if cfg.allow_clipboard {
                    if let Some(cb) = &self.clipboard {
                        cb.set_enabled(enabled);
                    }
                }
            }
            ViewerControl::Clipboard { text } => {
                if cfg.allow_clipboard {
                    if let Some(cb) = &self.clipboard {
                        cb.set(text);
                    }
                }
            }
            ViewerControl::TypeText { text } => {
                if self.video.control {
                    let _ = self.input_tx.send(InputEvent::Text { text });
                }
            }
            ViewerControl::Chat { text } => {
                if self.window.is_none() {
                    self.open_window();
                }
                match &mut self.window {
                    Some(w) => w.chat(&text).await,
                    None => info!("Chat vom Techniker: {text}"),
                }
            }
            ViewerControl::ListDir { path } => {
                let msg = if cfg.allow_files {
                    files::list_dir(path).await
                } else {
                    files_disabled()
                };
                self.ctrl(&msg).await;
            }
            ViewerControl::Download { id, path } => {
                if cfg.allow_files {
                    info!("Download angefordert: {path}");
                    tokio::spawn(files::send_file(self.link.clone(), id, path));
                } else {
                    self.ctrl(&files_disabled()).await;
                }
            }
        }
        Ok(())
    }

    async fn on_password(&mut self, response: &str) -> Result<()> {
        if !self.access.password_possible() {
            return Ok(());
        }
        if let Some(wait) = self.access.locked_out() {
            self.ctrl(&AgentControl::AuthResult {
                ok: false,
                message: Some(format!("Zu viele Fehlversuche – Kennwort-Anmeldung für {} min gesperrt", wait.as_secs().div_ceil(60))),
            })
            .await;
            return Ok(());
        }
        let message = remvia_proto::auth_message(&self.nonce, &self.agent_fp, self.viewer_fp()?);
        match self.access.verify(&message, response) {
            Some(method) => self.authorize(method).await,
            None => {
                self.access.record_failure();
                self.attempts += 1;
                warn!("Sitzung {}: falsches Kennwort ({}/{MAX_AUTH_ATTEMPTS})", short(&self.id), self.attempts);
                self.ctrl(&AgentControl::AuthResult {
                    ok: false,
                    message: Some("Falsches Kennwort".into()),
                })
                .await;
                if self.attempts >= MAX_AUTH_ATTEMPTS {
                    self.end("Zu viele Fehlversuche").await;
                }
            }
        }
        Ok(())
    }

    async fn on_confirm_request(&mut self, viewer_name: String) -> Result<()> {
        if !self.access.confirm_possible() {
            self.ctrl(&AgentControl::AuthResult {
                ok: false,
                message: Some("Bestätigung am Gerät ist deaktiviert – bitte Kennwort verwenden".into()),
            })
            .await;
            return Ok(());
        }
        if self.confirm_task.is_some() {
            return Ok(());
        }
        self.set_viewer_name(&viewer_name);
        let code = security_code(&self.agent_fp, self.viewer_fp()?);
        info!("Sitzung {}: frage Benutzer am Gerät (Code {code})", short(&self.id));

        let events = self.events.clone();
        let viewer = self.viewer_name.clone();
        self.confirm_task = Some(tokio::spawn(async move {
            let res = ui::confirm(&viewer, &code, CONFIRM_TIMEOUT).await;
            let _ = events.send(Ev::Confirmed(res));
        }));
        Ok(())
    }

    /// Schließt einen offenen Bestätigungsdialog (der Dialog-Prozess wird
    /// mit dem Abbruch beendet, unter Android schließt die App ihn).
    fn cancel_confirm(&mut self) {
        if let Some(task) = self.confirm_task.take() {
            task.abort();
        }
    }

    fn set_viewer_name(&mut self, name: &str) {
        let name: String = name.trim().chars().filter(|c| !c.is_control()).take(60).collect();
        if !name.is_empty() {
            self.viewer_name = name;
        }
    }

    async fn on_confirmed(&mut self, res: Result<bool>) {
        self.confirm_task = None;
        // Inzwischen per Kennwort angemeldet: die Antwort (auch „Ablehnen“
        // oder ein geschlossener Dialog) spielt keine Rolle mehr.
        if self.is_authorized() {
            return;
        }
        match res {
            Ok(true) => self.authorize(Method::Confirmed).await,
            Ok(false) => {
                self.ctrl(&AgentControl::AuthResult {
                    ok: false,
                    message: Some("Der Zugriff wurde am Gerät abgelehnt".into()),
                })
                .await;
                self.end("Am Gerät abgelehnt").await;
            }
            Err(e) => {
                warn!("Bestätigung nicht möglich: {e:#}");
                self.ctrl(&AgentControl::AuthResult {
                    ok: false,
                    message: Some(format!("Bestätigung am Gerät nicht möglich: {e}")),
                })
                .await;
            }
        }
    }

    async fn authorize(&mut self, method: Method) {
        info!("Sitzung {}: angemeldet per {}", short(&self.id), method.label());
        self.method = Some(method);
        self.authorized.store(true, Ordering::Relaxed);
        // Hat der Viewer zusätzlich eine Bestätigung angefragt, den Dialog
        // am Gerät wieder schließen.
        self.cancel_confirm();
        self.ctrl(&AgentControl::AuthResult { ok: true, message: None }).await;

        if let Err(e) = self.start_streaming().await {
            warn!("Video konnte nicht gestartet werden: {e:#}");
            self.ctrl(&AgentControl::Error { message: format!("Bildübertragung: {e}") }).await;
            self.end("Video-Fehler").await;
            return;
        }
        if self.access.config().allow_clipboard && crate::remote::host().is_some() {
            if let Some(tx) = &self.video_cmd {
                let _ = tx.send(VideoCommand::Clipboard(ClipboardCommand::Start));
                self.clipboard = Some(Clipboard::Remote(tx.clone()));
            }
        } else if self.access.config().allow_clipboard {
            let (tx, mut rx) = mpsc::unbounded_channel();
            self.clipboard = Some(Clipboard::Local(ClipboardSync::start(tx)));
            let events = self.events.clone();
            tokio::spawn(async move {
                while let Some(t) = rx.recv().await {
                    if events.send(Ev::LocalClipboard(t)).is_err() {
                        break;
                    }
                }
            });
        }
        // Unbeaufsichtigter Zugriff (dauerhaftes Kennwort): kein Fenster beim
        // Verbinden. Schreibt der Techniker im Chat, öffnet es sich trotzdem.
        if opens_window_on_start(method) {
            self.open_window();
        }
        register_active(
            ActiveSession {
                session_id: self.id.clone(),
                viewer_name: self.viewer_name.clone(),
            },
            self.events.clone(),
        );
    }

    fn open_window(&mut self) {
        let (tx, mut rx) = mpsc::unbounded_channel();
        match ui::Window::session(&self.viewer_name, tx) {
            Ok(w) => {
                self.window = Some(w);
                let events = self.events.clone();
                tokio::spawn(async move {
                    while let Some(ev) = rx.recv().await {
                        if events.send(Ev::Ui(ev)).is_err() {
                            break;
                        }
                    }
                });
            }
            Err(e) => warn!("Sitzungsfenster nicht verfügbar: {e:#}"),
        }
    }

    async fn on_ui(&mut self, ev: UiEvent) {
        match ev {
            UiEvent::Chat(text) => self.ctrl(&AgentControl::Chat { text }).await,
            UiEvent::EndSession => {
                info!("Sitzung vom Benutzer am Gerät beendet");
                self.ctrl(&AgentControl::SessionEnded {
                    reason: "Die Sitzung wurde am Gerät beendet".into(),
                })
                .await;
                // Kurz warten, damit die Nachricht ankommt.
                tokio::time::sleep(Duration::from_millis(200)).await;
                self.end("Am Gerät beendet").await;
            }
            UiEvent::Closed => self.window = None,
            UiEvent::NewOtp
            | UiEvent::Request(_)
            | UiEvent::Show
            | UiEvent::Quit
            | UiEvent::CheckUpdate
            | UiEvent::Restart
            | UiEvent::DisconnectSession(_) => {}
        }
    }

    // -------------------------------------------------------------- Video

    async fn start_streaming(&mut self) -> Result<()> {
        let Some(input) = self.input_rx.take() else { return Ok(()) };
        let (frames_tx, frames_rx) = mpsc::channel::<EncodedFrame>(4);
        self.link.start_video(frames_rx).await?;

        let (cmd_tx, cmd_rx) = std::sync::mpsc::channel();
        let (vev_tx, mut vev_rx) = mpsc::unbounded_channel();
        self.pipeline = Some(VideoPipeline::start(
            self.video,
            Channels {
                frames: frames_tx,
                input,
                commands: cmd_rx,
                events: vev_tx,
                keyframe: self.keyframe.clone(),
            },
        ));
        self.video_cmd = Some(cmd_tx);

        let events = self.events.clone();
        tokio::spawn(async move {
            while let Some(ev) = vev_rx.recv().await {
                if events.send(Ev::Video(ev)).is_err() {
                    break;
                }
            }
        });
        Ok(())
    }

    async fn on_video(&mut self, ev: VideoEvent) {
        let cfg = self.access.config();
        match ev {
            VideoEvent::Ready { monitors, current, resolution_change } => {
                let msg = AgentControl::SessionInfo {
                    monitors,
                    monitor: current,
                    control: self.video.control,
                    clipboard: cfg.allow_clipboard,
                    files: cfg.allow_files,
                    codec: self.video.codec,
                    resolution_change,
                    audio: crate::audio::is_available(),
                };
                self.ctrl(&msg).await;
            }
            VideoEvent::MonitorChanged(index) => self.ctrl(&AgentControl::MonitorChanged { index }).await,
            // Viewer zeigen `Error` als Hinweis an, ohne die Sitzung zu beenden.
            VideoEvent::Notice(message) => self.ctrl(&AgentControl::Error { message }).await,
            VideoEvent::Clipboard(text) => {
                if cfg.allow_clipboard {
                    self.ctrl(&AgentControl::Clipboard { text }).await;
                }
            }
            VideoEvent::Failed(message) => {
                self.ctrl(&AgentControl::Error { message: format!("Bildübertragung: {message}") }).await;
                self.end("Bildübertragung fehlgeschlagen").await;
            }
        }
    }

    // -------------------------------------------------------------- Dateien

    async fn on_file_text(&mut self, msg: FileMessage) {
        let allowed = self.is_authorized() && self.access.config().allow_files;
        match msg {
            FileMessage::Start { id, name, size } => {
                if !allowed {
                    let _ = send_file_msg(self.link.as_ref(), &FileMessage::Error { id, message: "Dateiübertragung nicht erlaubt".into() }).await;
                    return;
                }
                if let Some(old) = self.upload.take() {
                    old.abort().await;
                }
                match Upload::begin(self.access.config().upload_dir.clone(), id, &name, size).await {
                    Ok(up) => {
                        info!("Upload: {} ({size} Bytes)", up.path.display());
                        self.upload = Some(up);
                    }
                    Err(e) => {
                        let _ = send_file_msg(self.link.as_ref(), &FileMessage::Error { id, message: format!("{e:#}") }).await;
                    }
                }
            }
            FileMessage::End { id } => {
                let Some(up) = self.upload.take().filter(|u| u.id == id) else { return };
                let reply = match up.finish().await {
                    Ok(path) => FileMessage::Saved { id, path: path.display().to_string() },
                    Err(e) => FileMessage::Error { id, message: format!("{e:#}") },
                };
                let _ = send_file_msg(self.link.as_ref(), &reply).await;
            }
            FileMessage::Error { id, .. } => {
                if let Some(up) = self.upload.take() {
                    if up.id == id {
                        up.abort().await;
                    } else {
                        self.upload = Some(up);
                    }
                }
            }
            FileMessage::Saved { .. } => {}
        }
    }

    async fn on_file_data(&mut self, data: BytesMut) {
        let Some(up) = self.upload.as_mut() else { return };
        if let Err(e) = up.write(&data).await {
            let id = up.id;
            if let Some(up) = self.upload.take() {
                up.abort().await;
            }
            let _ = send_file_msg(self.link.as_ref(), &FileMessage::Error { id, message: format!("{e:#}") }).await;
        }
    }
}

impl Drop for Actor {
    fn drop(&mut self) {
        unregister_active(&self.id);
    }
}

struct ActiveRegistry {
    entries: Mutex<BTreeMap<SessionId, (ActiveSession, mpsc::UnboundedSender<Ev>)>>,
    watch: watch::Sender<Vec<ActiveSession>>,
}

fn active_registry() -> &'static ActiveRegistry {
    static REG: OnceLock<ActiveRegistry> = OnceLock::new();
    REG.get_or_init(|| {
        let (watch, _) = watch::channel(Vec::new());
        ActiveRegistry {
            entries: Mutex::new(BTreeMap::new()),
            watch,
        }
    })
}

fn register_active(info: ActiveSession, tx: mpsc::UnboundedSender<Ev>) {
    let reg = active_registry();
    let list = {
        let mut map = reg.entries.lock().unwrap_or_else(|e| e.into_inner());
        map.insert(info.session_id.clone(), (info, tx));
        map.values().map(|(s, _)| s.clone()).collect()
    };
    reg.watch.send_replace(list);
}

fn unregister_active(session_id: &str) {
    let reg = active_registry();
    let list = {
        let mut map = reg.entries.lock().unwrap_or_else(|e| e.into_inner());
        if map.remove(session_id).is_none() {
            return;
        }
        map.values().map(|(s, _)| s.clone()).collect()
    };
    reg.watch.send_replace(list);
}

/// Beobachtet alle aktuell angemeldeten Sitzungen (WebRTC, Relay und LAN).
pub fn subscribe_active() -> watch::Receiver<Vec<ActiveSession>> {
    active_registry().watch.subscribe()
}

/// Trennt eine aktive Sitzung vom Gerät aus (wie „Sitzung beenden“).
pub fn disconnect(session_id: &str) -> bool {
    let reg = active_registry();
    let tx = {
        let map = reg.entries.lock().unwrap_or_else(|e| e.into_inner());
        map.get(session_id).map(|(_, tx)| tx.clone())
    };
    if let Some(tx) = tx {
        tx.send(Ev::Ui(UiEvent::EndSession)).is_ok()
    } else {
        false
    }
}

fn files_disabled() -> AgentControl {
    AgentControl::Error {
        message: "Dateiübertragung ist auf diesem Gerät deaktiviert".into(),
    }
}

/// Ob nach der Anmeldung gleich das Sitzungsfenster aufgeht. Beim
/// dauerhaften Kennwort (unbeaufsichtigter Zugriff) nicht.
fn opens_window_on_start(method: Method) -> bool {
    method != Method::Password
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_only_for_attended_access() {
        assert!(!opens_window_on_start(Method::Password));
        assert!(opens_window_on_start(Method::OneTime));
        assert!(opens_window_on_start(Method::Confirmed));
    }

    #[test]
    fn active_session_can_be_disconnected_and_unregistered() {
        let id = "test-disconnect-session".to_string();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let watch = subscribe_active();

        register_active(
            ActiveSession {
                session_id: id.clone(),
                viewer_name: "Alice".into(),
            },
            tx,
        );
        assert!(watch.borrow().iter().any(|s| s.session_id == id && s.viewer_name == "Alice"));

        assert!(disconnect(&id));
        assert!(matches!(rx.try_recv(), Ok(Ev::Ui(UiEvent::EndSession))));

        unregister_active(&id);
        assert!(!watch.borrow().iter().any(|s| s.session_id == id));
        assert!(!disconnect(&id));
    }
}
