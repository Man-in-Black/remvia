//! Netzwerkseite des nativen Viewers: Signaling über `/ws/viewer`, dann
//! WebRTC (direkt, P2P) oder Relay (verschlüsselt über den Server).
//! Kommt WebRTC nicht zustande, wird automatisch auf das Relay gewechselt.
//!
//! Läuft in einem eigenen Thread mit Tokio-Runtime; die Oberfläche bekommt
//! [`NetEvent`]s und schickt [`NetCmd`]s.

use std::{
    sync::{mpsc as stdmpsc, Arc},
    time::{Duration, Instant},
};

use anyhow::{anyhow, bail, Context, Result};
use bytes::{Bytes, BytesMut};
use futures_util::{SinkExt, StreamExt};
use remvia_core::relay::{self, kind, KeyPair, Role, Sealer, VideoAssembler};
use remvia_proto::{
    sdp_fingerprint, AgentControl, FileMessage, IceCandidate, IceServer, ServerToViewer,
    VideoCodec, ViewerToServer, INPUT_UNRELIABLE_CHANNEL, RELAY_SESSION_ID_LEN,
};
use rtc::interceptor::Registry;
use rtc::media::io::sample_builder::SampleBuilder;
use rtc::peer_connection::configuration::interceptor_registry::register_default_interceptors;
use rtc::peer_connection::configuration::media_engine::{
    MediaEngine, MIME_TYPE_H264, MIME_TYPE_OPUS, MIME_TYPE_VP8,
};
use rtc::peer_connection::configuration::RTCConfigurationBuilder;
use rtc::peer_connection::sdp::RTCSessionDescription;
use rtc::peer_connection::transport::RTCIceServer;
use rtc::rtcp::payload_feedbacks::picture_loss_indication::PictureLossIndication;
use rtc::rtp::codec::{h264::H264Packet, vp8::Vp8Packet};
use rtc::rtp_transceiver::rtp_sender::{RTCPFeedback, RTCRtpCodec, RTCRtpCodecParameters, RtpCodecKind};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::{client::IntoClientRequest, http::HeaderValue, Message};
use webrtc::data_channel::{DataChannel, DataChannelEvent};
use webrtc::media_stream::track_remote::{TrackRemote, TrackRemoteEvent};
use webrtc::peer_connection::{
    PeerConnection, PeerConnectionBuilder, PeerConnectionEventHandler, RTCIceCandidateInit, RTCPeerConnectionIceEvent,
    RTCPeerConnectionState,
};

/// Ohne Direktverbindung nach dieser Zeit auf das Relay wechseln.
const ICE_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone)]
pub struct Params {
    /// `ws://…`/`wss://…` des Servers oder (Direktverbindung) des Geräts.
    pub server: String,
    pub token: Option<String>,
    pub device_id: String,
    pub relay: bool,
}

pub enum NetEvent {
    Status(String),
    /// Sitzung angelegt; Name und Betriebssystem des Geräts.
    Started { hostname: String, os: remvia_proto::Os },
    /// Verbindung steht; Fingerabdrücke für Anmeldung und Sicherheitscode.
    Secure { agent_fp: String, viewer_fp: String, how: &'static str },
    Control(AgentControl),
    FileText(FileMessage),
    FileData(Bytes),
    Video { codec: VideoCodec, data: Bytes, keyframe: bool },
    /// Ein einzelnes Opus-Audio-Paket (48 kHz Stereo, 20 ms).
    Audio(Bytes),
    Closed(String),
}

pub enum NetCmd {
    Control(String),
    Input(String),
    /// Latenzarme Mausbewegung (ungeordneter DataChannel `input-fast` wenn verfügbar).
    InputFast(String),
    KeyframeRequest,
    Close,
}

/// Dateikanal: Kopf-Nachrichten und Inhalt in fester Reihenfolge.
pub enum FileOut {
    Text(String),
    Data(Bytes),
}

#[derive(Clone)]
pub struct Handle {
    pub cmds: mpsc::UnboundedSender<NetCmd>,
    /// Dateikanal (begrenzt → Flusskontrolle für Uploads).
    pub files: mpsc::Sender<FileOut>,
}

type Notify = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone)]
struct Out {
    tx: stdmpsc::Sender<NetEvent>,
    notify: Notify,
}

impl Out {
    fn send(&self, ev: NetEvent) {
        let _ = self.tx.send(ev);
        (self.notify)();
    }
}

pub fn start(params: Params, events: stdmpsc::Sender<NetEvent>, notify: Notify) -> Handle {
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (file_tx, file_rx) = mpsc::channel(64);
    let out = Out { tx: events, notify };
    std::thread::Builder::new()
        .name("remvia-net".into())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build() {
                Ok(rt) => rt,
                Err(e) => return out.send(NetEvent::Closed(format!("Laufzeit: {e}"))),
            };
            rt.block_on(run(params, out, cmd_rx, file_rx));
        })
        .expect("Netzwerk-Thread");
    Handle { cmds: cmd_tx, files: file_tx }
}

enum Outcome {
    Closed(String),
    /// WebRTC klappt nicht → erneut über das Relay.
    Fallback(String),
}

async fn run(
    params: Params,
    out: Out,
    mut cmds: mpsc::UnboundedReceiver<NetCmd>,
    mut files: mpsc::Receiver<FileOut>,
) {
    let mut relay = params.relay;
    loop {
        let res = attempt(&params, relay, &out, &mut cmds, &mut files).await;
        match res {
            Ok(Outcome::Fallback(reason)) if !relay => {
                out.send(NetEvent::Status(format!("{reason} – verbinde über den Server (Relay) …")));
                relay = true;
            }
            Ok(Outcome::Fallback(reason)) | Ok(Outcome::Closed(reason)) => return out.send(NetEvent::Closed(reason)),
            Err(e) => return out.send(NetEvent::Closed(format!("{e:#}"))),
        }
    }
}

/// Verbindung über WebRTC: DataChannels und Video-Track.
#[derive(Default)]
struct Rtc {
    pc: Option<Arc<dyn PeerConnection>>,
    control: Option<Arc<dyn DataChannel>>,
    input: Option<Arc<dyn DataChannel>>,
    input_fast: Option<Arc<dyn DataChannel>>,
    files: Option<Arc<dyn DataChannel>>,
    track: Option<(Arc<dyn TrackRemote>, u32)>,
    connected: bool,
    pending_ice: Vec<IceCandidate>,
}

enum Internal {
    Ice(IceCandidate),
    State(RTCPeerConnectionState),
    Channel(Arc<dyn DataChannel>),
    Track(Arc<dyn TrackRemote>),
}

struct Handler {
    tx: mpsc::UnboundedSender<Internal>,
}

#[async_trait::async_trait]
impl PeerConnectionEventHandler for Handler {
    async fn on_ice_candidate(&self, event: RTCPeerConnectionIceEvent) {
        if let Ok(init) = event.candidate.to_json() {
            let _ = self.tx.send(Internal::Ice(IceCandidate {
                candidate: init.candidate,
                sdp_mid: init.sdp_mid,
                sdp_mline_index: init.sdp_mline_index,
            }));
        }
    }
    async fn on_connection_state_change(&self, state: RTCPeerConnectionState) {
        let _ = self.tx.send(Internal::State(state));
    }
    async fn on_data_channel(&self, dc: Arc<dyn DataChannel>) {
        let _ = self.tx.send(Internal::Channel(dc));
    }
    async fn on_track(&self, track: Arc<dyn TrackRemote>) {
        let _ = self.tx.send(Internal::Track(track));
    }
}

async fn new_peer(ice: Vec<IceServer>, tx: mpsc::UnboundedSender<Internal>) -> Result<Arc<dyn PeerConnection>> {
    let runtime = webrtc::runtime::default_runtime().context("keine Async-Runtime")?;
    let h264 = RTCRtpCodecParameters {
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
        payload_type: 102,
    };
    let vp8 = RTCRtpCodecParameters {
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
        payload_type: 96,
    };
    let opus = RTCRtpCodecParameters {
        rtp_codec: RTCRtpCodec {
            mime_type: MIME_TYPE_OPUS.to_owned(),
            clock_rate: 48000,
            channels: 2,
            sdp_fmtp_line: "minptime=10;useinbandfec=1".to_owned(),
            rtcp_feedback: vec![],
        },
        payload_type: 111,
    };
    let mut media = MediaEngine::default();
    media.register_codec(h264, RtpCodecKind::Video)?;
    media.register_codec(vp8, RtpCodecKind::Video)?;
    media.register_codec(opus, RtpCodecKind::Audio)?;
    let registry = register_default_interceptors(Registry::new(), &mut media)?;
    let config = RTCConfigurationBuilder::new()
        .with_ice_servers(
            ice.into_iter()
                .map(|s| RTCIceServer {
                    urls: s.urls,
                    username: s.username.unwrap_or_default(),
                    credential: s.credential.unwrap_or_default(),
                })
                .collect(),
        )
        .build();
    let pc = PeerConnectionBuilder::new()
        .with_configuration(config)
        .with_media_engine(media)
        .with_interceptor_registry(registry)
        .with_handler(Arc::new(Handler { tx }))
        .with_runtime(runtime)
        .with_udp_addrs(vec!["0.0.0.0:0".to_string()])
        .with_data_channel_send_buffer_limit(4 * 1024 * 1024)
        .build()
        .await?;
    Ok(Arc::new(pc))
}

/// Liest einen DataChannel und reicht Nachrichten an die Oberfläche.
async fn read_channel(dc: Arc<dyn DataChannel>, label: String, out: Out) {
    while let Some(ev) = dc.poll().await {
        match ev {
            DataChannelEvent::OnMessage(msg) => match label.as_str() {
                "control" => match serde_json::from_slice::<AgentControl>(&msg.data) {
                    Ok(m) => out.send(NetEvent::Control(m)),
                    Err(e) => eprintln!("Steuer-Nachricht ungültig: {e}"),
                },
                "files" if msg.is_string => {
                    if let Ok(m) = serde_json::from_slice::<FileMessage>(&msg.data) {
                        out.send(NetEvent::FileText(m));
                    }
                }
                "files" => out.send(NetEvent::FileData(msg.data.freeze())),
                _ => {}
            },
            DataChannelEvent::OnClose => {
                if label == "control" {
                    out.send(NetEvent::Closed("Verbindung beendet".into()));
                }
                break;
            }
            _ => {}
        }
    }
}

/// Setzt VP8- oder H.264-Bilder aus RTP-Paketen zusammen.
async fn read_track(track: Arc<dyn TrackRemote>, out: Out) {
    enum Builder {
        Vp8(SampleBuilder<Vp8Packet>),
        H264(SampleBuilder<H264Packet>),
    }
    let mut builder: Option<Builder> = None;
    let mut need_key = true;
    let mut last_pli: Option<Instant> = None;
    while let Some(ev) = track.poll().await {
        if let TrackRemoteEvent::OnRtpPacket(pkt) = ev {
            let now = Instant::now();
            let ssrc = pkt.header.ssrc;
            if builder.is_none() {
                let is_h264 = track
                    .codec(ssrc)
                    .await
                    .map(|c| c.mime_type.eq_ignore_ascii_case(MIME_TYPE_H264))
                    .unwrap_or(pkt.header.payload_type == 102);
                builder = Some(if is_h264 {
                    Builder::H264(
                        SampleBuilder::new(512, H264Packet::default(), 90000)
                            .with_max_time_delay(Duration::from_millis(500)),
                    )
                } else {
                    Builder::Vp8(
                        SampleBuilder::new(512, Vp8Packet::default(), 90000)
                            .with_max_time_delay(Duration::from_millis(500)),
                    )
                });
            }
            let (codec, samples): (VideoCodec, Vec<_>) = match builder.as_mut().unwrap() {
                Builder::Vp8(b) => {
                    b.push(now, pkt);
                    let mut list = Vec::new();
                    while let Some(s) = b.pop(now) {
                        list.push(s);
                    }
                    (VideoCodec::Vp8, list)
                }
                Builder::H264(b) => {
                    b.push(now, pkt);
                    let mut list = Vec::new();
                    while let Some(s) = b.pop(now) {
                        list.push(s);
                    }
                    (VideoCodec::H264, list)
                }
            };
            for sample in samples {
                let keyframe = match codec {
                    VideoCodec::Vp8 => relay::is_vp8_keyframe(&sample.data),
                    VideoCodec::H264 => relay::is_h264_keyframe(&sample.data),
                };
                if sample.prev_dropped_packets > sample.prev_padding_packets && !keyframe {
                    need_key = true;
                }
                if need_key && !keyframe {
                    if last_pli.is_none_or(|t| t.elapsed() >= Duration::from_millis(250)) {
                        last_pli = Some(now);
                        let _ = track
                            .write_rtcp(vec![Box::new(PictureLossIndication {
                                sender_ssrc: 0,
                                media_ssrc: ssrc,
                            })])
                            .await;
                    }
                    continue;
                }
                if keyframe {
                    need_key = false;
                }
                out.send(NetEvent::Video { codec, data: sample.data, keyframe });
            }
        }
    }
}

/// Empfängt Opus-RTP-Pakete von einem Audio-Track und reicht sie direkt weiter.
async fn read_audio_track(track: Arc<dyn TrackRemote>, out: Out) {
    while let Some(ev) = track.poll().await {
        if let TrackRemoteEvent::OnRtpPacket(pkt) = ev {
            if !pkt.payload.is_empty() {
                out.send(NetEvent::Audio(pkt.payload));
            }
        }
    }
}

fn relay_frame(sid: &str, sealed: Vec<u8>) -> Message {
    let mut b = Vec::with_capacity(sid.len() + sealed.len());
    b.extend_from_slice(sid.as_bytes());
    b.extend_from_slice(&sealed);
    Message::Binary(b.into())
}

async fn attempt(
    params: &Params,
    relay: bool,
    out: &Out,
    cmds: &mut mpsc::UnboundedReceiver<NetCmd>,
    files: &mut mpsc::Receiver<FileOut>,
) -> Result<Outcome> {
    out.send(NetEvent::Status(if relay { "Verbinde über den Server (Relay) …".into() } else { "Verbinde …".into() }));
    let url = format!("{}/ws/viewer", params.server.trim_end_matches('/'));
    let mut req = url.as_str().into_client_request()?;
    if let Some(t) = &params.token {
        req.headers_mut().insert("Authorization", HeaderValue::from_str(&format!("Bearer {t}"))?);
    }
    let connector = url.starts_with("wss://").then(crate::tls::connector);
    let (ws, _) = tokio_tungstenite::connect_async_tls_with_config(req, None, false, connector)
        .await
        .with_context(|| format!("{url} nicht erreichbar"))?;
    let (mut ws_tx, mut ws_rx) = ws.split();
    let send = |m: &ViewerToServer| Message::text(serde_json::to_string(m).expect("JSON"));

    let mut keys = if relay { Some(KeyPair::generate()) } else { None };
    ws_tx
        .send(send(&ViewerToServer::Connect {
            device_id: params.device_id.clone(),
            relay_key: keys.as_ref().map(KeyPair::public_b64),
        }))
        .await?;

    let (int_tx, mut int_rx) = mpsc::unbounded_channel::<Internal>();
    let mut session: Option<String> = None;
    let mut rtc = Rtc::default();
    let mut sealer: Option<Sealer> = None;
    let mut opener = None;
    let mut queued: Vec<Bytes> = vec![];
    let mut assembler = VideoAssembler::default();
    let mut relay_codec = VideoCodec::Vp8;
    let ice_deadline = tokio::time::sleep(ICE_TIMEOUT);
    tokio::pin!(ice_deadline);
    let mut ping = tokio::time::interval(Duration::from_secs(30));

    let outcome = loop {
        tokio::select! {
            msg = ws_rx.next() => {
                let msg = match msg {
                    Some(Ok(m)) => m,
                    Some(Err(e)) => break Outcome::Closed(format!("Verbindung zum Server: {e}")),
                    None => break Outcome::Closed("Verbindung zum Server getrennt".into()),
                };
                match msg {
                    Message::Text(t) => {
                        let Ok(m) = serde_json::from_str::<ServerToViewer>(t.as_str()) else { continue };
                        match m {
                            ServerToViewer::SessionStarted { session_id, ice_servers, device } => {
                                out.send(NetEvent::Started { hostname: device.hostname, os: device.os });
                                if !relay {
                                    rtc.pc = Some(new_peer(ice_servers, int_tx.clone()).await?);
                                }
                                session = Some(session_id);
                            }
                            ServerToViewer::Offer { session_id, sdp } if Some(&session_id) == session.as_ref() => {
                                let Some(pc) = rtc.pc.clone() else { continue };
                                let agent_fp = sdp_fingerprint(&sdp).ok_or_else(|| anyhow!("Offer ohne Fingerabdruck"))?;
                                pc.set_remote_description(RTCSessionDescription::offer(sdp)?).await?;
                                for c in rtc.pending_ice.drain(..) {
                                    let _ = pc.add_ice_candidate(RTCIceCandidateInit {
                                        candidate: c.candidate, sdp_mid: c.sdp_mid, sdp_mline_index: c.sdp_mline_index, ..Default::default()
                                    }).await;
                                }
                                let answer = pc.create_answer(None).await?;
                                pc.set_local_description(answer).await?;
                                let local = pc.local_description().await.ok_or_else(|| anyhow!("keine lokale Beschreibung"))?;
                                let viewer_fp = sdp_fingerprint(&local.sdp).ok_or_else(|| anyhow!("Answer ohne Fingerabdruck"))?;
                                ws_tx.send(send(&ViewerToServer::Answer { session_id, sdp: local.sdp })).await?;
                                out.send(NetEvent::Secure { agent_fp, viewer_fp, how: "DTLS" });
                            }
                            ServerToViewer::IceCandidate { candidate, .. } => {
                                match &rtc.pc {
                                    Some(pc) if pc.remote_description().await.is_some() => {
                                        let _ = pc.add_ice_candidate(RTCIceCandidateInit {
                                            candidate: candidate.candidate, sdp_mid: candidate.sdp_mid,
                                            sdp_mline_index: candidate.sdp_mline_index, ..Default::default()
                                        }).await;
                                    }
                                    _ => rtc.pending_ice.push(candidate),
                                }
                            }
                            ServerToViewer::RelayAccept { session_id, key } if Some(&session_id) == session.as_ref() => {
                                let kp = keys.take().ok_or_else(|| anyhow!("Relay nicht angefragt"))?;
                                let viewer_fp = kp.fingerprint();
                                let ch = kp.finish(Role::Viewer, &key)?;
                                let agent_fp = ch.peer_fingerprint.clone();
                                sealer = Some(ch.sealer);
                                opener = Some(ch.opener);
                                out.send(NetEvent::Secure { agent_fp, viewer_fp, how: "Relay, AES-256-GCM" });
                                for f in std::mem::take(&mut queued) {
                                    relay_in(&f, opener.as_mut().expect("gesetzt"), &mut assembler, &mut relay_codec, out)?;
                                }
                            }
                            ServerToViewer::SessionClosed { reason, .. } => break Outcome::Closed(reason),
                            ServerToViewer::Error { message } => break Outcome::Closed(message),
                            _ => {}
                        }
                    }
                    Message::Binary(b) => {
                        let Some(sid) = &session else { continue };
                        if b.len() < RELAY_SESSION_ID_LEN || &b[..RELAY_SESSION_ID_LEN] != sid.as_bytes() {
                            continue;
                        }
                        let frame = b.slice(RELAY_SESSION_ID_LEN..);
                        match opener.as_mut() {
                            Some(o) => relay_in(&frame, o, &mut assembler, &mut relay_codec, out)?,
                            None => queued.push(frame),
                        }
                    }
                    Message::Close(_) => break Outcome::Closed("Verbindung zum Server getrennt".into()),
                    _ => {}
                }
            }
            Some(ev) = int_rx.recv() => match ev {
                Internal::Ice(c) => {
                    if let Some(sid) = &session {
                        ws_tx.send(send(&ViewerToServer::IceCandidate { session_id: sid.clone(), candidate: c })).await?;
                    }
                }
                Internal::State(s) => match s {
                    RTCPeerConnectionState::Connected => rtc.connected = true,
                    RTCPeerConnectionState::Failed if !rtc.connected => break Outcome::Fallback("Keine Direktverbindung".into()),
                    RTCPeerConnectionState::Failed | RTCPeerConnectionState::Closed => break Outcome::Closed("Verbindung abgebrochen".into()),
                    _ => {}
                },
                Internal::Channel(dc) => {
                    let label = dc.label().await.unwrap_or_default();
                    match label.as_str() {
                        "control" => rtc.control = Some(dc.clone()),
                        "input" => rtc.input = Some(dc.clone()),
                        l if l == INPUT_UNRELIABLE_CHANNEL => rtc.input_fast = Some(dc.clone()),
                        "files" => rtc.files = Some(dc.clone()),
                        _ => {}
                    }
                    tokio::spawn(read_channel(dc, label, out.clone()));
                }
                Internal::Track(track) => {
                    if track.kind().await == RtpCodecKind::Audio {
                        tokio::spawn(read_audio_track(track, out.clone()));
                    } else {
                        let ssrc = track.ssrcs().await.first().copied().unwrap_or(0);
                        rtc.track = Some((track.clone(), ssrc));
                        tokio::spawn(read_track(track, out.clone()));
                    }
                }
            },
            _ = &mut ice_deadline, if !relay && !rtc.connected => {
                break Outcome::Fallback("Keine Direktverbindung".into());
            }
            _ = ping.tick() => {
                ws_tx.send(Message::Ping(Bytes::new())).await?;
            }
            Some(cmd) = cmds.recv() => {
                let (k, payload, fast): (u8, Bytes, bool) = match cmd {
                    NetCmd::Close => break Outcome::Closed("Getrennt".into()),
                    NetCmd::Control(t) => (kind::CONTROL, t.into(), false),
                    NetCmd::Input(t) => (kind::INPUT, t.into(), false),
                    NetCmd::InputFast(t) => (kind::INPUT, t.into(), true),
                    NetCmd::KeyframeRequest => (kind::KEYFRAME_REQUEST, Bytes::new(), false),
                };
                if let (Some(s), Some(sid)) = (sealer.as_mut(), &session) {
                    ws_tx.send(relay_frame(sid, s.seal(k, &payload))).await?;
                } else {
                    let dc = match k {
                        kind::CONTROL => &rtc.control,
                        kind::INPUT if fast && rtc.input_fast.is_some() => &rtc.input_fast,
                        kind::INPUT => &rtc.input,
                        _ => {
                            if let Some((t, ssrc)) = &rtc.track {
                                let _ = t.write_rtcp(vec![Box::new(PictureLossIndication { sender_ssrc: 0, media_ssrc: *ssrc })]).await;
                            }
                            continue;
                        }
                    };
                    if let Some(dc) = dc {
                        let _ = dc.send_text(std::str::from_utf8(&payload).unwrap_or("")).await;
                    }
                }
            }
            Some(f) = files.recv() => {
                if let (Some(s), Some(sid)) = (sealer.as_mut(), &session) {
                    let sealed = match &f {
                        FileOut::Text(t) => s.seal(kind::FILE_TEXT, t.as_bytes()),
                        FileOut::Data(d) => s.seal(kind::FILE_DATA, d),
                    };
                    ws_tx.send(relay_frame(sid, sealed)).await?;
                } else if let Some(dc) = &rtc.files {
                    let res = match f {
                        FileOut::Text(t) => dc.send_text(&t).await,
                        FileOut::Data(d) => dc.send(BytesMut::from(&d[..])).await,
                    };
                    res.map_err(|e| anyhow!("Datei senden: {e}"))?;
                }
            }
        }
    };

    if let Some(sid) = session {
        let _ = ws_tx.send(send(&ViewerToServer::Disconnect { session_id: sid })).await;
    }
    if let Some(pc) = rtc.pc {
        let _ = pc.close().await;
    }
    let _ = ws_tx.close().await;
    Ok(outcome)
}

fn relay_in(
    frame: &[u8],
    opener: &mut relay::Opener,
    asm: &mut VideoAssembler,
    codec: &mut VideoCodec,
    out: &Out,
) -> Result<()> {
    let (k, data) = opener.open(frame)?;
    match k {
        kind::CONTROL => match serde_json::from_slice::<AgentControl>(&data) {
            Ok(m) => {
                if let AgentControl::SessionInfo { codec: c, .. } = &m {
                    *codec = *c;
                }
                out.send(NetEvent::Control(m));
            }
            Err(e) => eprintln!("Steuer-Nachricht ungültig: {e}"),
        },
        kind::FILE_TEXT => {
            if let Ok(m) = serde_json::from_slice::<FileMessage>(&data) {
                out.send(NetEvent::FileText(m));
            }
        }
        kind::FILE_DATA => out.send(NetEvent::FileData(Bytes::from(data))),
        kind::VIDEO => {
            if let Some((keyframe, frame)) = asm.push(&data) {
                out.send(NetEvent::Video { codec: *codec, data: Bytes::from(frame), keyframe });
            }
        }
        kind::AUDIO => out.send(NetEvent::Audio(Bytes::from(data))),
        other => bail!("Unbekannter Relay-Rahmen {other}"),
    }
    Ok(())
}
