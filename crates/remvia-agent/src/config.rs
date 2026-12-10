//! Persistente Agent-Konfiguration (Geräte-ID).

use std::path::PathBuf;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize)]
pub struct AgentConfig {
    pub device_id: String,
}

fn config_path() -> Result<PathBuf> {
    let dir = dirs::config_dir().context("Konfigurationsverzeichnis nicht gefunden")?;
    Ok(dir.join("remvia").join("agent.json"))
}

/// Lädt die Konfiguration oder legt beim ersten Start eine neue Geräte-ID an.
pub fn load_or_create() -> Result<AgentConfig> {
    let path = config_path()?;
    if let Ok(text) = std::fs::read_to_string(&path) {
        let cfg: AgentConfig = serde_json::from_str(&text)
            .with_context(|| format!("{} ist ungültig", path.display()))?;
        return Ok(cfg);
    }
    let cfg = AgentConfig {
        device_id: new_device_id(),
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&path, serde_json::to_string_pretty(&cfg)?)
        .with_context(|| format!("{} konnte nicht geschrieben werden", path.display()))?;
    Ok(cfg)
}

/// Zufällige 9-stellige Geräte-ID (100000000–999999999).
pub fn new_device_id() -> String {
    let bytes = uuid::Uuid::new_v4().into_bytes();
    let n = u64::from_le_bytes(bytes[..8].try_into().expect("8 Bytes"));
    (100_000_000 + n % 900_000_000).to_string()
}

#[cfg(test)]
mod tests {
    #[test]
    fn device_id_has_nine_digits() {
        for _ in 0..100 {
            let id = super::new_device_id();
            assert_eq!(id.len(), 9);
            assert!(id.bytes().all(|b| b.is_ascii_digit()));
        }
    }
}
