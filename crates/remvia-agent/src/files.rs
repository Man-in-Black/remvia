//! Dateiübertragung und Verzeichnisliste.
//!
//! - Upload (Viewer → Gerät): landet im Upload-Ordner, Dateiname wird
//!   bereinigt, vorhandene Dateien werden nicht überschrieben.
//! - Download (Gerät → Viewer): beliebige Datei, die das Benutzerkonto lesen
//!   darf – nur in einer angemeldeten Sitzung.
//!
//! Dateisystemzugriffe laufen über [`with_fs`]: im Windows-Dienst mit der
//! Identität des an der Konsole angemeldeten Benutzers (nicht als SYSTEM),
//! sonst als der Benutzer des Agents. Ist im Dienstmodus niemand
//! angemeldet, gibt es keinen Dateizugriff.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use bytes::Bytes;
use remvia_proto::{AgentControl, DirEntry, FileMessage, FILE_CHUNK_SIZE};
use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncWriteExt},
};

use crate::link::{send_file_msg, DynLink};

/// Ordner des Benutzers, in dessen Namen auf Dateien zugegriffen wird.
struct FsUser {
    home: Option<PathBuf>,
    upload: PathBuf,
}

/// Führt blockierende Dateisystemarbeit im Namen des richtigen Benutzers aus.
async fn with_fs<T: Send + 'static>(f: impl FnOnce(&FsUser) -> Result<T> + Send + 'static) -> Result<T> {
    #[cfg(windows)]
    if crate::winsvc::console().is_some() {
        let token = crate::winsvc::console_user_token()
            .context("Niemand am Gerät angemeldet – Dateizugriff erst nach der Anmeldung möglich")?;
        return tokio::task::spawn_blocking(move || {
            let user = FsUser {
                home: remvia_win::folders::profile(&token),
                upload: remvia_win::folders::downloads(&token)
                    .or_else(|| remvia_win::folders::profile(&token).map(|p| p.join("Downloads")))
                    .context("Downloads-Ordner des Benutzers unbekannt")?
                    .join("Remvia"),
            };
            remvia_win::security::impersonate(&token, || f(&user))?
        })
        .await?;
    }
    tokio::task::spawn_blocking(move || {
        f(&FsUser { home: crate::config::home_dir(), upload: crate::config::default_upload_dir() })
    })
    .await?
}

// ------------------------------------------------------------------ Verzeichnisse

pub async fn list_dir(path: Option<String>) -> AgentControl {
    match list_dir_inner(path).await {
        Ok(msg) => msg,
        Err(e) => AgentControl::Error {
            message: format!("Verzeichnis: {e:#}"),
        },
    }
}

async fn list_dir_inner(path: Option<String>) -> Result<AgentControl> {
    with_fs(move |user| list_dir_sync(path, user)).await
}

fn list_dir_sync(path: Option<String>, user: &FsUser) -> Result<AgentControl> {
    let dir = match path {
        Some(p) if !p.is_empty() => PathBuf::from(p),
        _ => user.home.clone().context("kein Home-Verzeichnis")?,
    };
    let dir = std::fs::canonicalize(&dir).with_context(|| format!("{} nicht gefunden", dir.display()))?;

    let mut entries = Vec::new();
    for e in std::fs::read_dir(&dir)? {
        let Ok(e) = e else { continue };
        let name = e.file_name().to_string_lossy().into_owned();
        let Ok(meta) = e.metadata() else { continue };
        entries.push(DirEntry {
            name,
            is_dir: meta.is_dir(),
            size: if meta.is_dir() { 0 } else { meta.len() },
        });
    }
    // Ordner zuerst, versteckte Einträge zuletzt, sonst alphabetisch.
    entries.sort_by(|a, b| {
        (!a.is_dir, a.name.starts_with('.'), a.name.to_lowercase())
            .cmp(&(!b.is_dir, b.name.starts_with('.'), b.name.to_lowercase()))
    });

    Ok(AgentControl::DirListing {
        path: dir.display().to_string(),
        parent: dir.parent().map(|p| p.display().to_string()),
        entries,
    })
}

// ------------------------------------------------------------------ Download

/// Sendet eine Datei über den Dateikanal. Die Send-Puffergrenze der
/// PeerConnection sorgt für Flusskontrolle.
pub async fn send_file(link: DynLink, id: u32, path: String) {
    if let Err(e) = send_file_inner(&link, id, &path).await {
        let _ = send_file_msg(link.as_ref(), &FileMessage::Error { id, message: format!("{e:#}") }).await;
    }
}

async fn send_file_inner(link: &DynLink, id: u32, path: &str) -> Result<()> {
    let path = PathBuf::from(path);
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "datei".into());
    // Öffnen mit den Rechten des Benutzers; gelesen wird danach über das Handle.
    let (file, meta) = with_fs(move |_| {
        let file = std::fs::File::open(&path).context("Datei nicht gefunden oder nicht lesbar")?;
        let meta = file.metadata().context("Dateimetadaten nicht lesbar")?;
        if !meta.is_file() {
            bail!("Nur Dateien können heruntergeladen werden");
        }
        Ok((file, meta))
    })
    .await?;
    let mut file = File::from_std(file);

    send_file_msg(link.as_ref(), &FileMessage::Start { id, name, size: meta.len() }).await?;
    let mut buf = vec![0u8; FILE_CHUNK_SIZE];
    loop {
        let n = file.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        link.file_data(Bytes::copy_from_slice(&buf[..n])).await?;
    }
    send_file_msg(link.as_ref(), &FileMessage::End { id }).await?;
    Ok(())
}

// ------------------------------------------------------------------ Upload

pub struct Upload {
    pub id: u32,
    pub path: PathBuf,
    file: File,
    expected: u64,
    written: u64,
}

/// Prüft, ob ein Stammname unter Windows für ein Gerät reserviert ist.
fn is_windows_reserved(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("");
    matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

/// Nur den Dateinamen übernehmen – keine Pfadangaben, keine Steuerzeichen,
/// keine unter Windows reservierten Gerätenamen.
pub fn sanitize_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = base
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|'))
        .collect();
    let cleaned = cleaned
        .trim()
        .trim_start_matches('.')
        .trim_end_matches(['.', ' '])
        .to_string();
    if cleaned.is_empty() {
        "datei".into()
    } else if is_windows_reserved(&cleaned) {
        format!("_{cleaned}")
    } else {
        cleaned
    }
}

/// Legt atomar eine neue Datei im Zielordner an: `datei.txt`, `datei (1).txt`, …
/// Überschreibt niemals bestehende Dateien (kein TOCTOU).
fn create_unique_file(dir: &Path, name: &str) -> Result<(PathBuf, std::fs::File)> {
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s.to_string(), format!(".{e}")),
        _ => (name.to_string(), String::new()),
    };
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    for i in 0u64.. {
        let candidate = if i == 0 {
            dir.join(name)
        } else {
            dir.join(format!("{stem} ({i}){ext}"))
        };
        match opts.open(&candidate) {
            Ok(file) => return Ok((candidate, file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e).context("Datei nicht anlegbar"),
        }
    }
    unreachable!("unendliche Folge")
}

impl Upload {
    /// `dir`: eingestellter Zielordner, sonst Downloads/Remvia des Benutzers.
    pub async fn begin(dir: Option<PathBuf>, id: u32, name: &str, size: u64) -> Result<Self> {
        let name = sanitize_name(name);
        let (path, file) = with_fs(move |user| {
            let dir = dir.unwrap_or_else(|| user.upload.clone());
            std::fs::create_dir_all(&dir).with_context(|| format!("Ordner {} nicht anlegbar", dir.display()))?;
            create_unique_file(&dir, &name)
        })
        .await?;
        Ok(Self { id, path, file: File::from_std(file), expected: size, written: 0 })
    }

    pub async fn write(&mut self, data: &[u8]) -> Result<()> {
        self.written += data.len() as u64;
        if self.written > self.expected {
            bail!("Mehr Daten als angekündigt");
        }
        self.file.write_all(data).await?;
        Ok(())
    }

    pub async fn finish(mut self) -> Result<PathBuf> {
        self.file.flush().await?;
        if self.written != self.expected {
            drop(self.file);
            remove(self.path).await;
            bail!("Unvollständig: {} von {} Bytes", self.written, self.expected);
        }
        Ok(self.path)
    }

    /// Abbruch: Teildatei löschen.
    pub async fn abort(self) {
        drop(self.file);
        remove(self.path).await;
    }
}

async fn remove(path: PathBuf) {
    let _ = with_fs(move |_| Ok(std::fs::remove_file(&path)?)).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_names() {
        assert_eq!(sanitize_name("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_name("C:\\Windows\\evil.exe"), "evil.exe");
        assert_eq!(sanitize_name(".bashrc"), "bashrc");
        assert_eq!(sanitize_name("a<b>c.txt"), "abc.txt");
        assert_eq!(sanitize_name(""), "datei");
        assert_eq!(sanitize_name("Bericht 2026.pdf"), "Bericht 2026.pdf");
        assert_eq!(sanitize_name("CON"), "_CON");
        assert_eq!(sanitize_name("nul.txt"), "_nul.txt");
        assert_eq!(sanitize_name("Com1.log"), "_Com1.log");
        assert_eq!(sanitize_name("name. ."), "name");
    }

    #[tokio::test]
    async fn upload_and_unique_names() {
        let dir = std::env::temp_dir().join(format!("remvia-test-{}", std::process::id()));
        let mut up = Upload::begin(Some(dir.clone()), 1, "a.txt", 3).await.unwrap();
        up.write(b"abc").await.unwrap();
        let p1 = up.finish().await.unwrap();
        assert_eq!(std::fs::read(&p1).unwrap(), b"abc");

        let up2 = Upload::begin(Some(dir.clone()), 2, "a.txt", 1).await.unwrap();
        assert!(up2.path.ends_with("a (1).txt"));
        assert!(up2.finish().await.is_err()); // 0 von 1 Bytes
        assert!(!dir.join("a (1).txt").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
