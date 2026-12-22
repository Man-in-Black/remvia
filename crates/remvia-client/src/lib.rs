//! Viewer-Kern: Verbindung zu einem Gerät (Signaling über den Server,
//! WebRTC oder Relay, direkt im LAN) und VP8-Decoder.
//!
//! Wird vom Desktop-Client (`remvia-ui`) und von der Android-App benutzt.

pub mod audio;
pub mod decode;
pub mod net;
pub mod tls;
