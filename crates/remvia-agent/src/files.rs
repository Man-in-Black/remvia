//! Dateiübertragung und Verzeichnisliste.
//!
//! - Upload (Viewer → Gerät): landet im Upload-Ordner, Dateiname wird
//!   bereinigt, vorhandene Dateien werden nicht überschrieben.
//! - Download (Gerät → Viewer): beliebige Datei, die das Benutzerkonto lesen
//!   darf – nur in einer angemeldeten Sitzung.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use bytes::Bytes;
use remvia_proto::{AgentControl, DirEntry, FileMessage, FILE_CHUNK_SIZE};
use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncWriteExt},
};

use crate::link::{send_file_msg, DynLink};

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
    let dir = match path {
        Some(p) if !p.is_empty() => PathBuf::from(p),
        _ => crate::config::home_dir().context("kein Home-Verzeichnis")?,
    };
    let dir = tokio::fs::canonicalize(&dir)
        .await
        .with_context(|| format!("{} nicht gefunden", dir.display()))?;

    let mut entries = Vec::new();
    let mut rd = tokio::fs::read_dir(&dir).await?;
    while let Some(e) = rd.next_entry().await? {
        let name = e.file_name().to_string_lossy().into_owned();
        let Ok(meta) = e.metadata().await else { continue };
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
    let meta = tokio::fs::metadata(&path).await.context("Datei nicht gefunden")?;
    if !meta.is_file() {
        bail!("Nur Dateien können heruntergeladen werden");
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "datei".into());
    let mut file = File::open(&path).await.context("Datei nicht lesbar")?;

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

/// Nur den Dateinamen übernehmen – keine Pfadangaben, keine Steuerzeichen.
pub fn sanitize_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = base
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|'))
        .collect();
    let cleaned = cleaned.trim().trim_start_matches('.').to_string();
    if cleaned.is_empty() {
        "datei".into()
    } else {
        cleaned
    }
}

/// Freier Name im Zielordner: `datei.txt`, `datei (1).txt`, …
fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let candidate = dir.join(name);
    if !candidate.exists() {
        return candidate;
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s.to_string(), format!(".{e}")),
        _ => (name.to_string(), String::new()),
    };
    (1..)
        .map(|i| dir.join(format!("{stem} ({i}){ext}")))
        .find(|p| !p.exists())
        .expect("unendliche Folge")
}

impl Upload {
    pub async fn begin(dir: &Path, id: u32, name: &str, size: u64) -> Result<Self> {
        tokio::fs::create_dir_all(dir)
            .await
            .with_context(|| format!("Ordner {} nicht anlegbar", dir.display()))?;
        let path = unique_path(dir, &sanitize_name(name));
        let file = File::create(&path).await.context("Datei nicht anlegbar")?;
        Ok(Self { id, path, file, expected: size, written: 0 })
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
            let _ = tokio::fs::remove_file(&self.path).await;
            bail!("Unvollständig: {} von {} Bytes", self.written, self.expected);
        }
        Ok(self.path)
    }

    /// Abbruch: Teildatei löschen.
    pub async fn abort(self) {
        drop(self.file);
        let _ = tokio::fs::remove_file(&self.path).await;
    }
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
    }

    #[tokio::test]
    async fn upload_and_unique_names() {
        let dir = std::env::temp_dir().join(format!("remvia-test-{}", std::process::id()));
        let mut up = Upload::begin(&dir, 1, "a.txt", 3).await.unwrap();
        up.write(b"abc").await.unwrap();
        let p1 = up.finish().await.unwrap();
        assert_eq!(std::fs::read(&p1).unwrap(), b"abc");

        let up2 = Upload::begin(&dir, 2, "a.txt", 1).await.unwrap();
        assert!(up2.path.ends_with("a (1).txt"));
        assert!(up2.finish().await.is_err()); // 0 von 1 Bytes
        assert!(!dir.join("a (1).txt").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
