//! Daten des Clients (`~/.config/remvia/client.json`, Rechte 0600):
//! Server-Login (API-Token), zuletzt verbundene Geräte und gemerkte
//! Schlüssel. Kennwörter werden nie gespeichert, nur der daraus abgeleitete
//! PBKDF2-Schlüssel – gebunden an das Salt des Geräts.

use std::{collections::HashMap, path::PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Recent {
    pub device_id: String,
    pub name: String,
    pub ts: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedKey {
    pub salt: String,
    pub iterations: u32,
    pub key: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Store {
    /// Server, für den das Token gilt (https://…).
    #[serde(default)]
    pub api_base: String,
    #[serde(default)]
    pub token: Option<String>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub viewer_name: String,
    #[serde(default)]
    pub recent: Vec<Recent>,
    #[serde(default)]
    pub keys: HashMap<String, SavedKey>,
    #[serde(default)]
    pub always_relay: bool,
}

fn path() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("remvia").join("client.json"))
}

pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl Store {
    pub fn load() -> Self {
        path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        let Some(p) = path() else { return };
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = p.with_extension("json.tmp");
        let Ok(json) = serde_json::to_string_pretty(self) else { return };
        if std::fs::write(&tmp, json).is_ok() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
            }
            let _ = std::fs::rename(&tmp, &p);
        }
    }

    pub fn add_recent(&mut self, device_id: &str, name: &str) {
        self.recent.retain(|r| r.device_id != device_id);
        self.recent.insert(0, Recent { device_id: device_id.into(), name: name.into(), ts: now() });
        self.recent.truncate(20);
    }

    /// Gemerkter Schlüssel, falls das Salt des Geräts noch passt.
    pub fn key_for(&self, device_id: &str, salt: &str, iterations: u32) -> Option<[u8; 32]> {
        let k = self.keys.get(device_id)?;
        if k.salt != salt || k.iterations != iterations {
            return None;
        }
        hex::decode(&k.key).ok()?.try_into().ok()
    }
}

/// https://… aus der Server-Adresse des Agents (ws/wss).
pub fn http_base(server: &str) -> String {
    let s = server.trim().trim_end_matches('/');
    if let Some(r) = s.strip_prefix("wss://") {
        format!("https://{r}")
    } else if let Some(r) = s.strip_prefix("ws://") {
        format!("http://{r}")
    } else {
        s.to_string()
    }
}

/// ws(s)://… für den Viewer.
pub fn ws_base(server: &str) -> String {
    let s = server.trim().trim_end_matches('/');
    if let Some(r) = s.strip_prefix("https://") {
        format!("wss://{r}")
    } else if let Some(r) = s.strip_prefix("http://") {
        format!("ws://{r}")
    } else {
        s.to_string()
    }
}

pub fn format_id(id: &str) -> String {
    id.as_bytes()
        .chunks(3)
        .map(|c| std::str::from_utf8(c).unwrap_or(""))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Windows: Konsolenprogramme (cmd, remvia-ui selbst) ohne eigenes
/// Konsolenfenster starten. Anderswo ohne Wirkung.
pub fn hide_console(_cmd: &mut std::process::Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        _cmd.creation_flags(CREATE_NO_WINDOW);
    }
}

/// Öffnet eine URL oder einen Ordner mit dem Standardprogramm.
pub fn open_external(target: &str) {
    let res = if cfg!(target_os = "windows") {
        let mut cmd = std::process::Command::new("cmd");
        cmd.args(["/C", "start", "", target]);
        hide_console(&mut cmd);
        cmd.spawn()
    } else if cfg!(target_os = "macos") {
        std::process::Command::new("open").arg(target).spawn()
    } else {
        std::process::Command::new("xdg-open").arg(target).spawn()
    };
    if let Err(e) = res {
        eprintln!("{target} konnte nicht geöffnet werden: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(http_base("wss://r.example/"), "https://r.example");
        assert_eq!(ws_base("https://r.example"), "wss://r.example");
        assert_eq!(ws_base("ws://127.0.0.1:8080"), "ws://127.0.0.1:8080");
    }

    #[test]
    fn saved_key_bound_to_salt() {
        let mut s = Store::default();
        s.keys.insert("1".into(), SavedKey { salt: "aa".into(), iterations: 5, key: hex::encode([7u8; 32]) });
        assert_eq!(s.key_for("1", "aa", 5), Some([7u8; 32]));
        assert_eq!(s.key_for("1", "bb", 5), None);
    }
}
