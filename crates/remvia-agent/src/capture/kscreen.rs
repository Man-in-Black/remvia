//! Auflösungssteuerung unter KDE Plasma Wayland über `kscreen-doctor`.
//!
//! - Liest angeschlossene und virtuelle Ausgänge über `kscreen-doctor --json`.
//! - Ändert Auflösung (`mode`) und Skalierung (`scale`) für physische oder
//!   virtuelle KWin-Ausgänge.
//! - Merkt sich die ursprüngliche Einstellung je Ausgang und stellt sie beim
//!   Zurücksetzen oder Sitzungsende automatisch wieder her.

use std::{collections::HashMap, process::Command};

use anyhow::{anyhow, bail, Context, Result};
use serde::Deserialize;
use tracing::{info, warn};

#[derive(Debug, Clone, Deserialize)]
pub struct KScreenConfig {
    #[serde(default)]
    pub outputs: Vec<KScreenOutput>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct KScreenOutput {
    pub name: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub connected: bool,
    #[serde(default)]
    pub pos: KScreenPos,
    #[serde(default)]
    pub size: KScreenSize,
    #[serde(default = "default_scale")]
    pub scale: f64,
    #[serde(rename = "currentModeId", default)]
    pub current_mode_id: String,
    #[serde(default)]
    pub modes: Vec<KScreenMode>,
}

fn default_scale() -> f64 {
    1.0
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct KScreenPos {
    pub x: i32,
    pub y: i32,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct KScreenSize {
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Deserialize)]
pub struct KScreenMode {
    pub id: String,
    #[serde(default)]
    pub size: KScreenSize,
    #[serde(rename = "refreshRate", default)]
    pub refresh_rate: f64,
}

#[derive(Debug, Clone)]
struct SavedOutput {
    mode_id: String,
    scale: f64,
}

#[derive(Default)]
pub struct KScreenManager {
    saved: HashMap<String, SavedOutput>,
}

/// Prüft, ob `kscreen-doctor` in dieser Sitzung nutzbar ist.
pub fn is_available() -> bool {
    query().is_ok()
}

/// Liest die aktuelle KDE-Monitor-Konfiguration über `kscreen-doctor --json`.
pub fn query() -> Result<KScreenConfig> {
    let out = Command::new("kscreen-doctor")
        .arg("--json")
        .output()
        .context("kscreen-doctor nicht verfügbar")?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        bail!("kscreen-doctor --json fehlgeschlagen: {}", stderr.trim());
    }
    parse_config(&out.stdout)
}

fn parse_config(raw: &[u8]) -> Result<KScreenConfig> {
    // Manche kscreen-doctor-Versionen geben vor dem JSON noch Textzeilen aus;
    // ab der ersten '{' parsen.
    let start = raw
        .iter()
        .position(|&b| b == b'{')
        .ok_or_else(|| anyhow!("kscreen-doctor lieferte kein JSON"))?;
    serde_json::from_slice(&raw[start..]).context("kscreen-doctor JSON ungültig")
}

fn is_virtual_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("virtual") || lower.starts_with("wl-") || lower.contains("virtual")
}

/// Findet den passenden KScreen-Ausgang für einen Portal-Monitor.
pub fn match_output(
    outputs: &[KScreenOutput],
    pos: Option<(i32, i32)>,
    size: Option<(f64, f64)>,
    prefer_virtual: bool,
) -> Option<&KScreenOutput> {
    let active: Vec<&KScreenOutput> = outputs
        .iter()
        .filter(|o| o.enabled && o.connected)
        .collect();
    if active.is_empty() {
        return None;
    }
    if prefer_virtual {
        if let Some(v) = active.iter().find(|o| is_virtual_name(&o.name)) {
            return Some(v);
        }
    }
    if let Some((px, py)) = pos {
        if let Some(m) = active.iter().find(|o| o.pos.x == px && o.pos.y == py) {
            return Some(m);
        }
    }
    if let Some((sw, sh)) = size {
        let sw = sw.round() as i64;
        let sh = sh.round() as i64;
        if let Some(m) = active.iter().find(|o| {
            let lw = (o.size.width as f64 / o.scale.max(0.1)).round() as i64;
            let lh = (o.size.height as f64 / o.scale.max(0.1)).round() as i64;
            (o.size.width as i64 == sw && o.size.height as i64 == sh) || (lw == sw && lh == sh)
        }) {
            return Some(m);
        }
    }
    if active.len() == 1 {
        return Some(active[0]);
    }
    active.first().copied()
}

/// Wählt den besten Modus für `width × height` (bevorzugt ~60 Hz bzw. höchste Bildrate).
pub fn find_mode(output: &KScreenOutput, width: u32, height: u32) -> Option<&KScreenMode> {
    output
        .modes
        .iter()
        .filter(|m| m.size.width == width && m.size.height == height)
        .max_by(|a, b| {
            a.refresh_rate
                .partial_cmp(&b.refresh_rate)
                .unwrap_or(std::cmp::Ordering::Equal)
        })
}

impl KScreenManager {
    /// Setzt die Auflösung des passenden Ausgangs auf `width × height` (Scale 1.0).
    pub fn set_resolution(
        &mut self,
        pos: Option<(i32, i32)>,
        size: Option<(f64, f64)>,
        prefer_virtual: bool,
        width: u32,
        height: u32,
    ) -> Result<String> {
        let cfg = query()?;
        let output = match_output(&cfg.outputs, pos, size, prefer_virtual)
            .ok_or_else(|| anyhow!("Kein aktiver KDE-Ausgang gefunden"))?;

        // Ursprüngliche Einstellung beim ersten Wechsel merken (nicht für temporäre virtuelle Ausgänge).
        if !is_virtual_name(&output.name) && !output.current_mode_id.is_empty() {
            self.saved
                .entry(output.name.clone())
                .or_insert_with(|| SavedOutput {
                    mode_id: output.current_mode_id.clone(),
                    scale: output.scale,
                });
        }

        let mode_spec = if let Some(m) = find_mode(output, width, height) {
            m.id.clone()
        } else if is_virtual_name(&output.name) {
            // KWin-Virtuelle Ausgänge akzeptieren unter Plasma 6 oft direkte Modus-Angaben.
            format!("{width}x{height}@60")
        } else {
            bail!(
                "Monitor {} unterstützt {}x{} nicht – bitte „Virtuelles Display“ wählen",
                output.name,
                width,
                height
            );
        };

        let mode_arg = format!("output.{}.mode.{}", output.name, mode_spec);
        let scale_arg = format!("output.{}.scale.1", output.name);
        info!("KDE-Auflösung setzen: kscreen-doctor {mode_arg} {scale_arg}");
        let res = Command::new("kscreen-doctor")
            .args([&mode_arg, &scale_arg])
            .output()
            .context("kscreen-doctor ausführen")?;
        if !res.status.success() {
            let stderr = String::from_utf8_lossy(&res.stderr);
            bail!(
                "Auflösung {}x{} auf {} fehlgeschlagen: {}",
                width,
                height,
                output.name,
                stderr.trim()
            );
        }
        Ok(output.name.clone())
    }

    /// Stellt alle geänderten physischen Ausgänge auf ihre ursprüngliche Auflösung zurück.
    pub fn restore_all(&mut self) {
        if self.saved.is_empty() {
            return;
        }
        let mut args = Vec::new();
        for (name, orig) in self.saved.drain() {
            args.push(format!("output.{name}.mode.{}", orig.mode_id));
            args.push(format!("output.{name}.scale.{}", orig.scale));
        }
        info!("Stelle ursprüngliche KDE-Auflösung wieder her: {}", args.join(" "));
        match Command::new("kscreen-doctor").args(&args).output() {
            Ok(out) if !out.status.success() => {
                warn!(
                    "kscreen-doctor Wiederherstellung fehlgeschlagen: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                );
            }
            Err(e) => warn!("kscreen-doctor Wiederherstellung: {e}"),
            _ => {}
        }
    }
}

impl Drop for KScreenManager {
    fn drop(&mut self) {
        self.restore_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{
        "outputs": [
            {
                "name": "HDMI-A-1",
                "enabled": true,
                "connected": true,
                "pos": { "x": 0, "y": 0 },
                "size": { "width": 1920, "height": 1080 },
                "scale": 1.0,
                "currentModeId": "1",
                "modes": [
                    { "id": "1", "name": "1920x1080@60", "size": { "width": 1920, "height": 1080 }, "refreshRate": 60.0 },
                    { "id": "2", "name": "1280x720@60", "size": { "width": 1280, "height": 720 }, "refreshRate": 60.0 }
                ]
            },
            {
                "name": "Virtual-1",
                "enabled": true,
                "connected": true,
                "pos": { "x": 1920, "y": 0 },
                "size": { "width": 1920, "height": 1080 },
                "scale": 1.0,
                "currentModeId": "10",
                "modes": [
                    { "id": "10", "name": "1920x1080@60", "size": { "width": 1920, "height": 1080 }, "refreshRate": 60.0 },
                    { "id": "11", "name": "3840x2160@60", "size": { "width": 3840, "height": 2160 }, "refreshRate": 60.0 }
                ]
            }
        ]
    }"#;

    #[test]
    fn parses_and_matches_physical_and_virtual_outputs() {
        let cfg = parse_config(SAMPLE.as_bytes()).unwrap();
        assert_eq!(cfg.outputs.len(), 2);

        let phys = match_output(&cfg.outputs, Some((0, 0)), Some((1920.0, 1080.0)), false).unwrap();
        assert_eq!(phys.name, "HDMI-A-1");
        assert!(find_mode(phys, 3840, 2160).is_none());
        assert_eq!(find_mode(phys, 1280, 720).unwrap().id, "2");

        let virt = match_output(&cfg.outputs, None, None, true).unwrap();
        assert_eq!(virt.name, "Virtual-1");
        assert_eq!(find_mode(virt, 3840, 2160).unwrap().id, "11");
    }
}
