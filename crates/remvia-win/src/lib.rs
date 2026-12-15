//! Windows-spezifische Bausteine für den Dienstmodus des Agents.
//!
//! - [`service`]: Dienst einrichten, entfernen und ausführen.
//! - [`console`]: aktive Konsolen-Sitzung und angemeldeter Benutzer.
//! - [`token`], [`spawn`]: Prozesse als SYSTEM oder als Benutzer in einer
//!   anderen Sitzung starten, verbunden über eine Pipe.
//! - [`desktop`]: Thread an den Eingabe-Desktop hängen (Sperrbildschirm,
//!   Anmeldung, UAC).
//! - [`dxgi`]: Bildschirmaufnahme per Desktop Duplication, auch auf dem
//!   gesicherten Desktop.
//! - [`sas`]: Strg+Alt+Entf auslösen.
//!
//! Auf anderen Plattformen ist die Bibliothek leer.

#![cfg(windows)]

pub mod autostart;
pub mod console;
pub mod desktop;
pub mod dxgi;
pub mod folders;
pub mod sas;
pub mod security;
pub mod service;
pub mod spawn;
pub mod token;
