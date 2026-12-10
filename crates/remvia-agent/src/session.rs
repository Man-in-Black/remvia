//! Eine WebRTC-Sitzung mit einem Viewer.

use std::{sync::Arc, time::Instant};

use anyhow::{anyhow, Context, Result};
use remvia_proto::{AgentToServer, IceCandidate, IceServer, InputEvent, SessionId, INPUT_CHANNEL};
use rtc::interceptor::Registry;
use rtc::media::Sample;
use rtc::media_stream::MediaStreamTrack;
use rtc::peer_connection::configuration::interceptor_registry::register_default_interceptors;
use rtc::peer_connection::configuration::media_engine::{MediaEngine, MIME_TYPE_VP8};
use rtc::peer_connection::configuration::RTCConfigurationBuilder;
use rtc::peer_connection::sdp::RTCSessionDescription;
use rtc::peer_connection::transport::RTCIceServer;
use rtc::rtp_transceiver::rtp_sender::{
    RTCPFeedback, RTCRtpCodec, RTCRtpCodecParameters, RTCRtpCodingParameters,
    RTCRtpEncodingParameters, RtpCodecKind,
};
use tokio::sync::mpsc;
use tracing::{debug, info, warn};
use webrtc::data_channel::{DataChannel, DataChannelEvent};
use webrtc::media_stream::track_local::static_sample::TrackLocalStaticSample;
use webrtc::media_stream::track_local::TrackLocal;
use webrtc::media_stream::Track;
use webrtc::peer_connection::{
    PeerConnection, PeerConnectionBuilder, PeerConnectionEventHandler, RTCIceCandidateInit,
    RTCPeerConnectionIceEvent, RTCPeerConnectionState,
};
use webrtc::rtp_transceiver::RtpSender;

use crate::video::{EncodedFrame, VideoPipeline, VideoSettings};

const VP8_PAYLOAD_TYPE: u8 = 96;

pub struct Session {
    id: SessionId,
    pc: Arc<dyn PeerConnection>,
}

#[derive(Debug)]
enum StateEvent {
    Connected,
    Ended(String),
}

struct Handler {
    session_id: SessionId,
    signal_tx: mpsc::UnboundedSender<AgentToServer>,
    state_tx: mpsc::UnboundedSender<StateEvent>,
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
            RTCPeerConnectionState::Connected => StateEvent::Connected,
            RTCPeerConnectionState::Failed => StateEvent::Ended("WebRTC-Verbindung fehlgeschlagen".into()),
            RTCPeerConnectionState::Closed => StateEvent::Ended("WebRTC-Verbindung geschlossen".into()),
            _ => return,
        };
        let _ = self.state_tx.send(ev);
    }
}

fn short(id: &str) -> &str {
    &id[..id.len().min(8)]
}

impl Session {
    /// Baut die PeerConnection auf und schickt das Offer an den Server.
    pub async fn start(
        session_id: SessionId,
        ice_servers: Vec<IceServer>,
        video: VideoSettings,
        signal_tx: mpsc::UnboundedSender<AgentToServer>,
    ) -> Result<Self> {
        let runtime = webrtc::runtime::default_runtime().context("keine Async-Runtime")?;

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
            payload_type: VP8_PAYLOAD_TYPE,
        };
        let mut media = MediaEngine::default();
        media.register_codec(vp8.clone(), RtpCodecKind::Video)?;
        let registry = register_default_interceptors(Registry::new(), &mut media)?;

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

        let (state_tx, mut state_rx) = mpsc::unbounded_channel();
        let handler = Arc::new(Handler {
            session_id: session_id.clone(),
            signal_tx: signal_tx.clone(),
            state_tx,
        });

        let pc = PeerConnectionBuilder::new()
            .with_configuration(config)
            .with_media_engine(media)
            .with_interceptor_registry(registry)
            .with_handler(handler)
            .with_runtime(runtime)
            .with_udp_addrs(vec!["0.0.0.0:0".to_string()])
            .build()
            .await?;
        let pc: Arc<dyn PeerConnection> = Arc::new(pc);

        // Video-Track
        let ssrc: u32 = u32::from_le_bytes(uuid::Uuid::new_v4().as_bytes()[..4].try_into()?);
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
                    codec: vp8.rtp_codec.clone(),
                    ..Default::default()
                }],
            ),
        )?);
        let sender = pc.add_track(Arc::clone(&track) as Arc<dyn TrackLocal>).await?;

        // DataChannel für Eingaben → Kanal zur Aufnahme-Sitzung
        let dc = pc.create_data_channel(INPUT_CHANNEL, None).await?;
        let (input_tx, input_rx) = mpsc::unbounded_channel::<InputEvent>();
        tokio::spawn(input_loop(dc, session_id.clone(), input_tx));
        let mut input_rx = Some(input_rx);

        // Offer erstellen und senden
        let offer = pc.create_offer(None).await?;
        pc.set_local_description(offer).await?;
        let local = pc
            .local_description()
            .await
            .ok_or_else(|| anyhow!("keine lokale Beschreibung"))?;
        signal_tx.send(AgentToServer::Offer {
            session_id: session_id.clone(),
            sdp: local.sdp.clone(),
        })?;

        // Sobald verbunden: Video starten. Bei Ende: Server informieren.
        let sid = session_id.clone();
        tokio::spawn(async move {
            let mut pipeline: Option<VideoPipeline> = None;
            while let Some(ev) = state_rx.recv().await {
                match ev {
                    StateEvent::Connected if pipeline.is_none() => {
                        let Some(input) = input_rx.take() else { continue };
                        match start_streaming(&track, &sender, video, input).await {
                            Ok(p) => pipeline = Some(p),
                            Err(e) => {
                                warn!("Video konnte nicht gestartet werden: {e:#}");
                                let _ = signal_tx.send(AgentToServer::SessionClosed {
                                    session_id: sid.clone(),
                                    reason: format!("Video-Fehler: {e}"),
                                });
                                break;
                            }
                        }
                    }
                    StateEvent::Connected => {}
                    StateEvent::Ended(reason) => {
                        let _ = signal_tx.send(AgentToServer::SessionClosed {
                            session_id: sid.clone(),
                            reason,
                        });
                        break;
                    }
                }
            }
            drop(pipeline);
        });

        Ok(Self { id: session_id, pc })
    }

    pub async fn set_answer(&self, sdp: String) -> Result<()> {
        self.pc
            .set_remote_description(RTCSessionDescription::answer(sdp)?)
            .await?;
        Ok(())
    }

    pub async fn add_ice_candidate(&self, c: IceCandidate) -> Result<()> {
        self.pc
            .add_ice_candidate(RTCIceCandidateInit {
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
        if let Err(e) = self.pc.close().await {
            debug!("Fehler beim Schließen: {e}");
        }
    }
}

/// Startet die Video-Pipeline und schreibt kodierte Bilder in den Track.
async fn start_streaming(
    track: &Arc<TrackLocalStaticSample>,
    sender: &Arc<dyn RtpSender>,
    video: VideoSettings,
    input: crate::capture::InputReceiver,
) -> Result<VideoPipeline> {
    let payload_type = sender
        .get_parameters()
        .await?
        .rtp_parameters
        .codecs
        .first()
        .map(|c| c.payload_type)
        .ok_or_else(|| anyhow!("kein ausgehandelter Codec"))?;
    let ssrc = *track
        .ssrcs()
        .await
        .first()
        .ok_or_else(|| anyhow!("Track ohne SSRC"))?;

    let (tx, mut rx) = mpsc::channel::<EncodedFrame>(4);
    let pipeline = VideoPipeline::start(video, tx, input);

    let track = Arc::clone(track);
    tokio::spawn(async move {
        while let Some(frame) = rx.recv().await {
            let sample = Sample {
                data: frame.data,
                duration: frame.duration,
                ..Sample::new(Instant::now())
            };
            if let Err(e) = track.sample_writer(ssrc, payload_type).write_sample(&sample).await {
                debug!("Sample nicht gesendet: {e}");
            }
        }
    });
    Ok(pipeline)
}

/// Liest Eingabe-Events vom Viewer und reicht sie an die Aufnahme-Sitzung weiter.
async fn input_loop(
    dc: Arc<dyn DataChannel>,
    session_id: SessionId,
    input_tx: mpsc::UnboundedSender<InputEvent>,
) {
    loop {
        match dc.poll().await {
            Some(DataChannelEvent::OnOpen) => info!("Sitzung {}: Eingabekanal offen", short(&session_id)),
            Some(DataChannelEvent::OnMessage(msg)) => match serde_json::from_slice::<InputEvent>(&msg.data) {
                Ok(ev) => {
                    debug!("Eingabe: {ev:?}");
                    if input_tx.send(ev).is_err() {
                        // Aufnahme beendet oder Nur-Ansehen – Events verwerfen.
                    }
                }
                Err(e) => warn!("Ungültiges Eingabe-Event: {e}"),
            },
            Some(DataChannelEvent::OnClose) | None => break,
            _ => {}
        }
    }
}
