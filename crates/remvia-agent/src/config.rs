//! Persistente Agent-Konfiguration (`~/.config/remvia/agent.json`).

use std::{path::PathBuf, sync::OnceLock};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::auth::PasswordVerifier;

/// Verzeichnisse, die die Plattform vorgibt (Android: App-Verzeichnisse).
/// Ohne Angabe gelten die üblichen Verzeichnisse des Benutzers.
#[derive(Debug, Clone)]
pub struct Dirs {
    /// Hier liegt `agent.json`.
    pub config: PathBuf,
    /// Standard-Zielordner für hochgeladene Dateien.
    pub upload: PathBuf,
    /// Startverzeichnis des Dateibrowsers.
    pub home: PathBuf,
}

static DIRS: OnceLock<Dirs> = OnceLock::new();

/// Einmal vor dem Laden der Konfiguration aufrufen.
pub fn set_dirs(dirs: Dirs) {
    let _ = DIRS.set(dirs);
}

/// Standard-Zielordner für Uploads (Downloads/Remvia).
pub fn default_upload_dir() -> PathBuf {
    if let Some(d) = DIRS.get() {
        return d.upload.clone();
    }
    dirs::download_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("Remvia")
}

/// Startverzeichnis für den Dateibrowser.
pub fn home_dir() -> Option<PathBuf> {
    DIRS.get().map(|d| d.home.clone()).or_else(dirs::home_dir)
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentConfig {
    pub device_id: String,

    /// Kennwort für dauerhaften (unbeaufsichtigten) Zugriff.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<PasswordVerifier>,

    /// Zugriff nach Bestätigung durch den Benutzer am Gerät erlauben.
    #[serde(default = "yes")]
    pub allow_confirm: bool,

    /// Zwischenablage-Synchronisation erlauben.
    #[serde(default = "yes")]
    pub allow_clipboard: bool,

    /// Dateiübertragung erlauben.
    #[serde(default = "yes")]
    pub allow_files: bool,

    /// Zielordner für hochgeladene Dateien (Standard: Downloads/Remvia).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upload_dir: Option<PathBuf>,
    /// Privater Ed25519-Schlüssel (Base64), mit dem sich das Gerät beim
    /// Server ausweist. Wird beim ersten Start erzeugt.
    #[serde(default)]
    pub identity_key: String,
    /// Server-Adresse (gespeichert als ws:// bzw. wss://; https:// wird beim
    /// Verbinden ebenfalls angenommen), im Hauptfenster änderbar.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    /// Direktverbindungen im lokalen Netz annehmen (ohne Server).
    #[serde(default)]
    pub lan_enabled: bool,
    /// Schließen (X) blendet das Hauptfenster nur aus; Remvia läuft im
    /// Infobereich weiter.
    #[serde(default = "yes")]
    pub close_to_tray: bool,
    /// Beim Start nur das Symbol im Infobereich anzeigen.
    #[serde(default)]
    pub start_minimized: bool,
    /// Regelmäßig nach neuen Versionen suchen (GitHub-Releases).
    #[serde(default = "yes")]
    pub auto_update: bool,
}

impl AgentConfig {
    pub fn upload_dir(&self) -> PathBuf {
        self.upload_dir.clone().unwrap_or_else(default_upload_dir)
    }

    pub fn save(&self) -> Result<()> {
        let path = config_path()?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(self)?)?;
        restrict_permissions(&tmp);
        std::fs::rename(&tmp, &path)
            .with_context(|| format!("{} konnte nicht geschrieben werden", path.display()))?;
        Ok(())
    }
}

/// Die Datei enthält den Kennwort-Prüfwert → nur für den Besitzer lesbar.
fn restrict_permissions(path: &std::path::Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    let _ = path;
}

pub fn config_path() -> Result<PathBuf> {
    if let Some(d) = DIRS.get() {
        return Ok(d.config.join("agent.json"));
    }
    let dir = dirs::config_dir().context("Konfigurationsverzeichnis nicht gefunden")?;
    Ok(dir.join("remvia").join("agent.json"))
}

/// Lädt die Konfiguration oder legt beim ersten Start eine neue Geräte-ID an.
pub fn load_or_create() -> Result<AgentConfig> {
    let path = config_path()?;
    if let Ok(text) = std::fs::read_to_string(&path) {
        let mut cfg: AgentConfig = serde_json::from_str(&text)
            .with_context(|| format!("{} ist ungültig", path.display()))?;
        if cfg.identity_key.is_empty() {
            cfg.identity_key = new_identity_key();
            cfg.save()?;
        }
        return Ok(cfg);
    }
    let cfg = AgentConfig {
        device_id: new_device_id(),
        password: None,
        allow_confirm: true,
        allow_clipboard: true,
        allow_files: true,
        upload_dir: None,
        identity_key: new_identity_key(),
        server: None,
        lan_enabled: false,
        close_to_tray: true,
        start_minimized: false,
        auto_update: true,
    };
    cfg.save()?;
    Ok(cfg)
}

fn new_identity_key() -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(crate::auth::random_bytes::<32>())
}

impl AgentConfig {
    pub fn signing_key(&self) -> Result<ed25519_dalek::SigningKey> {
        use base64::Engine;
        let raw = base64::engine::general_purpose::STANDARD.decode(&self.identity_key)?;
        let seed: [u8; 32] = raw.try_into().map_err(|_| anyhow::anyhow!("Geräteschlüssel ungültig"))?;
        Ok(ed25519_dalek::SigningKey::from_bytes(&seed))
    }
}

/// Zufällige 9-stellige Geräte-ID (100000000–999999999).
pub fn new_device_id() -> String {
    let n = u64::from_le_bytes(crate::auth::random_bytes::<8>());
    (100_000_000 + n % 900_000_000).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_id_has_nine_digits() {
        for _ in 0..100 {
            let id = new_device_id();
            assert_eq!(id.len(), 9);
            assert!(id.bytes().all(|b| b.is_ascii_digit()));
        }
    }

    #[test]
    fn old_config_gets_defaults() {
        let cfg: AgentConfig = serde_json::from_str(r#"{"device_id":"123456789"}"#).unwrap();
        assert!(cfg.allow_confirm && cfg.allow_clipboard && cfg.allow_files);
        assert!(cfg.password.is_none());
    }
}
