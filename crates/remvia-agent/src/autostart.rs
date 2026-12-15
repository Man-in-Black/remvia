//! Autostart des Agents bei der Anmeldung am System.
//!
//! - **Linux**: XDG-Autostart (`~/.config/autostart/remvia.desktop`, gleicher
//!   Dateiname wie `scripts/linux-package.sh`, damit die Portal-App-ID stimmt).
//! - **macOS**: LaunchAgent (`~/Library/LaunchAgents/org.remvia.agent.plist`).
//! - **Windows**: Registry (`HKCU\Software\Microsoft\Windows\CurrentVersion\Run`,
//!   Wert `Remvia`, identisch zum Windows-Installer). Im Dienstmodus übernimmt
//!   Windows den Start des Dienstes selbst.

use anyhow::Result;

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
use anyhow::Context;
#[cfg(any(target_os = "linux", target_os = "macos", test))]
use std::path::Path;

/// Prüft, ob der Benutzer-Autostart aktuell eingerichtet ist.
pub fn is_enabled() -> bool {
    #[cfg(target_os = "linux")]
    {
        desktop_file_path().is_ok_and(|p| p.is_file())
    }
    #[cfg(target_os = "macos")]
    {
        launch_agent_path().is_ok_and(|p| p.is_file())
    }
    #[cfg(windows)]
    {
        remvia_win::autostart::is_enabled()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        false
    }
}

/// Richtet den Benutzer-Autostart ein oder entfernt ihn.
pub fn set_enabled(enable: bool) -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        let path = desktop_file_path()?;
        if enable {
            let exe = current_exe()?;
            write_file(&path, &format_desktop_entry(&exe))
        } else {
            remove_if_exists(&path)
        }
    }
    #[cfg(target_os = "macos")]
    {
        let path = launch_agent_path()?;
        if enable {
            let exe = current_exe()?;
            write_file(&path, &format_launch_agent(&exe))
        } else {
            remove_if_exists(&path)
        }
    }
    #[cfg(windows)]
    {
        let exe = current_exe()?;
        remvia_win::autostart::set_enabled(enable, &exe)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        let _ = enable;
        anyhow::bail!("Autostart wird auf dieser Plattform nicht unterstützt")
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
fn current_exe() -> Result<std::path::PathBuf> {
    std::env::current_exe().context("Pfad der eigenen Programmdatei nicht gefunden")
}

#[cfg(target_os = "linux")]
fn desktop_file_path() -> Result<std::path::PathBuf> {
    let dir = dirs::config_dir().context("Konfigurationsverzeichnis nicht gefunden")?;
    Ok(dir.join("autostart").join("remvia.desktop"))
}

#[cfg(target_os = "macos")]
fn launch_agent_path() -> Result<std::path::PathBuf> {
    let home = dirs::home_dir().context("Benutzerverzeichnis nicht gefunden")?;
    Ok(home.join("Library").join("LaunchAgents").join("org.remvia.agent.plist"))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn write_file(path: &Path, content: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("Verzeichnis {} anlegen", parent.display()))?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, content)
        .with_context(|| format!("{} schreiben", path.display()))?;
    std::fs::rename(&tmp, path)
        .with_context(|| format!("{} ersetzen", path.display()))?;
    Ok(())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn remove_if_exists(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).with_context(|| format!("{} entfernen", path.display())),
    }
}

/// Formatiert den `Exec`-Pfad nach freedesktop.org Desktop Entry Specification.
#[cfg(any(target_os = "linux", test))]
fn format_desktop_entry(exe: &Path) -> String {
    let raw = exe.to_string_lossy();
    let needs_quotes = raw.chars().any(|c| {
        matches!(
            c,
            ' ' | '\t' | '\n' | '"' | '\'' | '\\' | '>' | '<' | '~' | '|' | '&' | ';' | '$'
                | '*' | '?' | '#' | '(' | ')' | '`'
        )
    });
    let exec = if needs_quotes {
        let mut out = String::with_capacity(raw.len() + 2);
        out.push('"');
        for c in raw.chars() {
            match c {
                '"' | '\\' | '$' | '`' => {
                    out.push('\\');
                    out.push(c);
                }
                '%' => out.push_str("%%"),
                _ => out.push(c),
            }
        }
        out.push('"');
        out
    } else {
        raw.replace('%', "%%")
    };
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=Remvia\n\
         GenericName=Fernwartung\n\
         Comment=Dieses Gerät fernwarten lassen oder andere Geräte fernsteuern\n\
         Exec={exec}\n\
         Icon=remvia\n\
         Terminal=false\n\
         Categories=Network;RemoteAccess;\n\
         StartupWMClass=remvia\n\
         X-GNOME-Autostart-enabled=true\n"
    )
}

#[cfg(any(target_os = "macos", test))]
fn format_launch_agent(exe: &Path) -> String {
    let escaped = xml_escape(&exe.to_string_lossy());
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>org.remvia.agent</string>
    <key>ProgramArguments</key>
    <array>
        <string>{escaped}</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <false/>
    <key>ProcessType</key>
    <string>Interactive</string>
</dict>
</plist>
"#
    )
}

#[cfg(any(target_os = "macos", test))]
fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_entry_plain_and_quoted_paths() {
        let plain = format_desktop_entry(Path::new("/usr/lib/remvia/remvia-agent"));
        assert!(plain.contains("Exec=/usr/lib/remvia/remvia-agent\n"));
        assert!(plain.contains("StartupWMClass=remvia\n"));

        let spaced = format_desktop_entry(Path::new("/opt/My Apps/remvia-agent"));
        assert!(spaced.contains("Exec=\"/opt/My Apps/remvia-agent\"\n"));

        let pct = format_desktop_entry(Path::new("/tmp/100%/remvia-agent"));
        assert!(pct.contains("Exec=/tmp/100%%/remvia-agent\n"));
    }

    #[test]
    fn launch_agent_escapes_xml() {
        let plist = format_launch_agent(Path::new("/Applications/Remvia & Co.app/Contents/MacOS/remvia-agent"));
        assert!(plist.contains("<string>org.remvia.agent</string>"));
        assert!(plist.contains("<string>/Applications/Remvia &amp; Co.app/Contents/MacOS/remvia-agent</string>"));
        assert!(plist.contains("<key>RunAtLoad</key>\n    <true/>"));
    }
}
