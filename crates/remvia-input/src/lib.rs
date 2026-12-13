//! Plattformnahe Eingabe für den Agent:
//!
//! - [`keymap`]: Browser-Tastencodes → evdev, Windows-Scancodes, macOS-Keycodes
//! - Windows (`SendInput`) und macOS (`CGEvent`): Bildschirm-Geometrie und
//!   Ausführen von Maus- und Tastatureingaben.
//!
//! Ohne C-Abhängigkeiten, damit sich der Code auch per Cross-Check prüfen lässt.

pub mod keymap;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

#[cfg(target_os = "macos")]
pub use macos::{control_permission, monitors, prepare_process, Injector};
#[cfg(target_os = "windows")]
pub use windows::{
    allow_foreground, attach_parent_console, control_permission, monitors, prepare_process, secure_desktop_active,
    Injector,
};

/// Ein Bildschirm in globalen Desktop-Koordinaten (Windows: physische Pixel,
/// macOS: Punkte). Mausbewegungen werden in diesem Raum ausgeführt.
#[derive(Debug, Clone, PartialEq)]
pub struct Monitor {
    /// Windows: `HMONITOR`, macOS: `CGDirectDisplayID`.
    pub id: u64,
    pub name: String,
    pub primary: bool,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Monitor {
    /// Normierte Position (0..1) → globale Koordinaten.
    pub fn point(&self, nx: f32, ny: f32) -> (f64, f64) {
        (
            self.x + nx.clamp(0.0, 1.0) as f64 * (self.width - 1.0).max(0.0),
            self.y + ny.clamp(0.0, 1.0) as f64 * (self.height - 1.0).max(0.0),
        )
    }
}

/// Mausrad: so viele Einheiten (Browser-Pixel) ergeben eine Raste.
pub const WHEEL_STEP: f32 = 100.0;

/// Sammelt Mausrad-Bewegungen und liefert ganze Rasten (vertikal, horizontal).
/// Vorzeichen wie im Browser: positiv = nach unten bzw. rechts.
#[derive(Debug, Default)]
pub struct WheelAccumulator {
    acc: (f32, f32),
}

impl WheelAccumulator {
    pub fn push(&mut self, dx: f32, dy: f32) -> (i32, i32) {
        self.acc.0 += dx;
        self.acc.1 += dy;
        let v = (self.acc.1 / WHEEL_STEP).trunc() as i32;
        let h = (self.acc.0 / WHEEL_STEP).trunc() as i32;
        self.acc.1 -= v as f32 * WHEEL_STEP;
        self.acc.0 -= h as f32 * WHEEL_STEP;
        (v, h)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wheel_accumulates() {
        let mut w = WheelAccumulator::default();
        assert_eq!(w.push(0.0, 40.0), (0, 0));
        assert_eq!(w.push(0.0, 70.0), (1, 0));
        assert_eq!(w.push(-250.0, -10.0), (0, -2));
    }

    #[test]
    fn monitor_point() {
        let m = Monitor { id: 1, name: "A".into(), primary: true, x: 1920.0, y: -100.0, width: 1280.0, height: 1024.0 };
        assert_eq!(m.point(0.0, 0.0), (1920.0, -100.0));
        assert_eq!(m.point(1.0, 1.0), (3199.0, 923.0));
        assert_eq!(m.point(2.0, -1.0), (3199.0, -100.0));
    }
}
