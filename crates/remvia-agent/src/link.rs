//! Sendeweg einer Sitzung zum Viewer: WebRTC (DataChannels + Video-Track)
//! oder Relay (verschlüsselte Rahmen über den Signaling-WebSocket).

use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Instant,
};

use anyhow::{anyhow, Result};
use bytes::{Bytes, BytesMut};
use remvia_core::relay::{self, kind, Sealer};
use rtc::media::Sample;
use tokio::sync::{mpsc, Mutex};
use tracing::debug;
use webrtc::{
    data_channel::DataChannel,
    media_stream::{track_local::static_sample::TrackLocalStaticSample, Track},
    rtp_transceiver::RtpSender,
};

use crate::{audio::EncodedAudio, video::EncodedFrame};

#[async_trait::async_trait]
pub trait Link: Send + Sync {
    /// Steuerkanal (JSON).
    async fn control(&self, text: String) -> Result<()>;
    /// Dateikanal, Kopf-Nachrichten (JSON).
    async fn file_text(&self, text: String) -> Result<()>;
    /// Dateikanal, Inhalt. Wartet, wenn der Sendepuffer voll ist.
    async fn file_data(&self, data: Bytes) -> Result<()>;
    /// Startet die Weitergabe kodierter Bilder.
    async fn start_video(&self, frames: mpsc::Receiver<EncodedFrame>) -> Result<()>;
    /// Startet die Weitergabe kodierter Audio-Pakete (Opus, 48 kHz Stereo).
    async fn start_audio(&self, frames: mpsc::Receiver<EncodedAudio>) -> Result<()>;
}

pub type DynLink = Arc<dyn Link>;

pub async fn send_control<T: serde::Serialize>(link: &dyn Link, msg: &T) -> Result<()> {
    link.control(serde_json::to_string(msg)?).await
}

pub async fn send_file_msg<T: serde::Serialize>(link: &dyn Link, msg: &T) -> Result<()> {
    link.file_text(serde_json::to_string(msg)?).await
}

// ------------------------------------------------------------------ WebRTC

pub struct WebRtcLink {
    pub control_dc: Arc<dyn DataChannel>,
    pub files_dc: Arc<dyn DataChannel>,
    pub track: Arc<TrackLocalStaticSample>,
    pub sender: Arc<dyn RtpSender>,
    pub audio_track: Arc<TrackLocalStaticSample>,
    pub audio_sender: Arc<dyn RtpSender>,
}

#[async_trait::async_trait]
impl Link for WebRtcLink {
    async fn control(&self, text: String) -> Result<()> {
        self.control_dc.send_text(&text).await?;
        Ok(())
    }

    async fn file_text(&self, text: String) -> Result<()> {
        self.files_dc.send_text(&text).await?;
        Ok(())
    }

    async fn file_data(&self, data: Bytes) -> Result<()> {
        // Die Send-Puffergrenze der PeerConnection sorgt für Flusskontrolle.
        self.files_dc.send(BytesMut::from(&data[..])).await?;
        Ok(())
    }

    async fn start_video(&self, mut frames: mpsc::Receiver<EncodedFrame>) -> Result<()> {
        let payload_type = self
            .sender
            .get_parameters()
            .await?
            .rtp_parameters
            .codecs
            .first()
            .map(|c| c.payload_type)
            .ok_or_else(|| anyhow!("kein ausgehandelter Codec"))?;
        let ssrc = *self
            .track
            .ssrcs()
            .await
            .first()
            .ok_or_else(|| anyhow!("Track ohne SSRC"))?;
        let track = Arc::clone(&self.track);
        tokio::spawn(async move {
            while let Some(frame) = frames.recv().await {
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
        Ok(())
    }

    async fn start_audio(&self, mut frames: mpsc::Receiver<EncodedAudio>) -> Result<()> {
        let payload_type = self
            .audio_sender
            .get_parameters()
            .await?
            .rtp_parameters
            .codecs
            .first()
            .map(|c| c.payload_type)
            .ok_or_else(|| anyhow!("kein ausgehandelter Audio-Codec"))?;
        let ssrc = *self
            .audio_track
            .ssrcs()
            .await
            .first()
            .ok_or_else(|| anyhow!("Audio-Track ohne SSRC"))?;
        let track = Arc::clone(&self.audio_track);
        tokio::spawn(async move {
            while let Some(frame) = frames.recv().await {
                let sample = Sample {
                    data: frame.data,
                    duration: frame.duration,
                    ..Sample::new(Instant::now())
                };
                if let Err(e) = track.sample_writer(ssrc, payload_type).write_sample(&sample).await {
                    debug!("Audio-Sample nicht gesendet: {e}");
                }
            }
        });
        Ok(())
    }
}

// ------------------------------------------------------------------ Relay

/// Rahmen für den Signaling-WebSocket (Sitzungs-ID + verschlüsselter Inhalt).
pub type RelayOut = mpsc::Sender<Bytes>;

pub struct RelayLink {
    session_id: String,
    /// Reihenfolge von Verschlüsselung und Versand muss übereinstimmen
    /// (implizite Zähler) – daher beides unter einer Sperre.
    sealer: Arc<Mutex<Sealer>>,
    out: RelayOut,
    /// Setzt die Video-Pipeline auf „nächstes Bild als Schlüsselbild“.
    keyframe: Arc<AtomicBool>,
    codec: remvia_proto::VideoCodec,
}

impl RelayLink {
    pub fn new(
        session_id: String,
        sealer: Sealer,
        out: RelayOut,
        keyframe: Arc<AtomicBool>,
        codec: remvia_proto::VideoCodec,
    ) -> Self {
        Self {
            session_id,
            sealer: Arc::new(Mutex::new(sealer)),
            out,
            keyframe,
            codec,
        }
    }

    fn frame(session_id: &str, sealed: Vec<u8>) -> Bytes {
        let mut b = Vec::with_capacity(session_id.len() + sealed.len());
        b.extend_from_slice(session_id.as_bytes());
        b.extend_from_slice(&sealed);
        Bytes::from(b)
    }

    async fn send(&self, kind: u8, data: &[u8]) -> Result<()> {
        let mut sealer = self.sealer.lock().await;
        let sealed = sealer.seal(kind, data);
        self.out
            .send(Self::frame(&self.session_id, sealed))
            .await
            .map_err(|_| anyhow!("Verbindung zum Server getrennt"))
    }
}

#[async_trait::async_trait]
impl Link for RelayLink {
    async fn control(&self, text: String) -> Result<()> {
        self.send(kind::CONTROL, text.as_bytes()).await
    }

    async fn file_text(&self, text: String) -> Result<()> {
        self.send(kind::FILE_TEXT, text.as_bytes()).await
    }

    async fn file_data(&self, data: Bytes) -> Result<()> {
        self.send(kind::FILE_DATA, &data).await
    }

    async fn start_video(&self, mut frames: mpsc::Receiver<EncodedFrame>) -> Result<()> {
        let sealer = Arc::clone(&self.sealer);
        let out = self.out.clone();
        let sid = self.session_id.clone();
        let keyframe = Arc::clone(&self.keyframe);
        let codec = self.codec;
        tokio::spawn(async move {
            let mut waiting_for_key = false;
            while let Some(frame) = frames.recv().await {
                let is_key = match codec {
                    remvia_proto::VideoCodec::Vp8 => relay::is_vp8_keyframe(&frame.data),
                    remvia_proto::VideoCodec::H264 => relay::is_h264_keyframe(&frame.data),
                };
                if waiting_for_key && !is_key {
                    continue; // Nach einem verworfenen Bild nur mit Schlüsselbild weiter.
                }
                let chunks = relay::video_chunks(&frame.data, is_key);
                let mut sealer = sealer.lock().await;
                // Bild nur ganz oder gar nicht senden; ist der Puffer voll
                // (Netz zu langsam), verwerfen und ein Schlüsselbild anfordern.
                if out.capacity() < chunks.len() {
                    if out.is_closed() {
                        break;
                    }
                    debug!("Relay: Bild verworfen (Netz zu langsam)");
                    waiting_for_key = true;
                    keyframe.store(true, Ordering::Relaxed);
                    continue;
                }
                waiting_for_key = false;
                for c in chunks {
                    let sealed = sealer.seal(kind::VIDEO, &c);
                    // Andere Sitzungen teilen sich den Kanal; reicht der Platz
                    // doch nicht, warten statt verwerfen (Zähler!).
                    if out.send(RelayLink::frame(&sid, sealed)).await.is_err() {
                        return;
                    }
                }
            }
        });
        Ok(())
    }

    async fn start_audio(&self, mut frames: mpsc::Receiver<EncodedAudio>) -> Result<()> {
        let sealer = Arc::clone(&self.sealer);
        let out = self.out.clone();
        let sid = self.session_id.clone();
        tokio::spawn(async move {
            while let Some(frame) = frames.recv().await {
                let mut sealer = sealer.lock().await;
                if out.capacity() < 2 {
                    if out.is_closed() {
                        break;
                    }
                    continue; // Audio bei Stau verwerfen statt verzögern
                }
                let sealed = sealer.seal(kind::AUDIO, &frame.data);
                if out.send(RelayLink::frame(&sid, sealed)).await.is_err() {
                    return;
                }
            }
        });
        Ok(())
    }
}
