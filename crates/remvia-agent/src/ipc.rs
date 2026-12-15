//! Protokoll zwischen Dienst und Helfer (Windows-Dienstmodus).
//!
//! Rahmen: `Art (u8) | Länge (u32, LE) | Nutzdaten`.
//! - Art 1: Steuernachricht als JSON ([`ToHelper`] bzw. [`FromHelper`]).
//! - Art 2: kodiertes Videobild: Dauer in µs (u64, LE), danach VP8-Daten.
//!
//! Die Verbindung ist eine private Pipe zwischen genau diesen beiden
//! Prozessen (siehe `remvia_win::spawn`).

use std::{io, time::Duration};

use bytes::Bytes;
use remvia_proto::InputEvent;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::video::{EncodedFrame, VideoCommand, VideoEvent, VideoSettings};

const KIND_JSON: u8 = 1;
const KIND_FRAME: u8 = 2;
/// Größere Rahmen gelten als Protokollfehler.
const MAX_LEN: usize = 32 * 1024 * 1024;

/// Dienst → Helfer.
#[derive(Debug, Serialize, Deserialize)]
pub enum ToHelper {
    /// Aufnahme starten (erste Nachricht).
    Start { settings: VideoSettings },
    Command(VideoCommand),
    Input(InputEvent),
    /// Nächstes Bild als Schlüsselbild.
    Keyframe,
}

/// Helfer → Dienst (außer Videobildern).
#[derive(Debug, Serialize, Deserialize)]
pub enum FromHelper {
    Event(VideoEvent),
    /// Viewer hat Strg+Alt+Entf gedrückt; nur der Dienst kann das auslösen.
    Sas,
}

/// Empfangener Rahmen.
pub enum Incoming<T> {
    Message(T),
    Frame(EncodedFrame),
}

pub async fn write_message<W: AsyncWrite + Unpin, T: Serialize>(w: &mut W, msg: &T) -> io::Result<()> {
    let json = serde_json::to_vec(msg).map_err(io::Error::other)?;
    write_raw(w, KIND_JSON, &[&json]).await
}

pub async fn write_frame<W: AsyncWrite + Unpin>(w: &mut W, frame: &EncodedFrame) -> io::Result<()> {
    let micros = u64::try_from(frame.duration.as_micros()).unwrap_or(u64::MAX);
    write_raw(w, KIND_FRAME, &[&micros.to_le_bytes(), &frame.data]).await
}

async fn write_raw<W: AsyncWrite + Unpin>(w: &mut W, kind: u8, parts: &[&[u8]]) -> io::Result<()> {
    let len: usize = parts.iter().map(|p| p.len()).sum();
    if len > MAX_LEN {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "Nachricht zu groß"));
    }
    let mut head = [0u8; 5];
    head[0] = kind;
    head[1..].copy_from_slice(&(len as u32).to_le_bytes());
    w.write_all(&head).await?;
    for p in parts {
        w.write_all(p).await?;
    }
    w.flush().await
}

/// Liest den nächsten Rahmen; `Ok(None)` bei sauberem Ende der Verbindung.
/// Nicht abbruchsicher: in einer eigenen Task lesen, nicht in `select!`.
pub async fn read<R: AsyncRead + Unpin, T: DeserializeOwned>(r: &mut R) -> io::Result<Option<Incoming<T>>> {
    let mut head = [0u8; 5];
    match r.read_exact(&mut head).await {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let len = u32::from_le_bytes(head[1..].try_into().expect("4 Bytes")) as usize;
    if len > MAX_LEN {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("Rahmen zu groß ({len} Bytes)")));
    }
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf).await?;
    match head[0] {
        KIND_JSON => {
            let msg = serde_json::from_slice(&buf).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            Ok(Some(Incoming::Message(msg)))
        }
        KIND_FRAME if len >= 8 => {
            let micros = u64::from_le_bytes(buf[..8].try_into().expect("8 Bytes"));
            let data = Bytes::from(buf).slice(8..);
            Ok(Some(Incoming::Frame(EncodedFrame { data, duration: Duration::from_micros(micros) })))
        }
        kind => Err(io::Error::new(io::ErrorKind::InvalidData, format!("unbekannte Rahmenart {kind}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::SourceKind;

    #[tokio::test]
    async fn rahmen_hin_und_zurueck() {
        let (mut a, mut b) = tokio::io::duplex(1024);
        let settings = VideoSettings { source: SourceKind::Screen, fps: 30, bitrate_kbps: 4000, max_width: 1920, control: true, codec: remvia_proto::VideoCodec::Vp8 };
        let writer = tokio::spawn(async move {
            write_message(&mut a, &ToHelper::Start { settings }).await.unwrap();
            write_frame(&mut a, &EncodedFrame { data: Bytes::from_static(b"vp8"), duration: Duration::from_millis(33) })
                .await
                .unwrap();
            write_message(&mut a, &ToHelper::Input(InputEvent::Text { text: "ä".into() })).await.unwrap();
        });
        match read::<_, ToHelper>(&mut b).await.unwrap() {
            Some(Incoming::Message(ToHelper::Start { settings })) => assert_eq!(settings.fps, 30),
            _ => panic!("Start erwartet"),
        }
        match read::<_, ToHelper>(&mut b).await.unwrap() {
            Some(Incoming::Frame(f)) => {
                assert_eq!(&f.data[..], b"vp8");
                assert_eq!(f.duration, Duration::from_millis(33));
            }
            _ => panic!("Bild erwartet"),
        }
        assert!(matches!(
            read::<_, ToHelper>(&mut b).await.unwrap(),
            Some(Incoming::Message(ToHelper::Input(InputEvent::Text { .. })))
        ));
        writer.await.unwrap();
        assert!(read::<_, ToHelper>(&mut b).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn zu_grosser_rahmen_ist_fehler() {
        let (mut a, mut b) = tokio::io::duplex(64);
        tokio::spawn(async move {
            let _ = a.write_all(&[1, 0xff, 0xff, 0xff, 0xff]).await;
        });
        assert!(read::<_, ToHelper>(&mut b).await.is_err());
    }
}
