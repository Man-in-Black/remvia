//! Nur ein Agent pro Benutzer (genauer: pro Konfigurationsverzeichnis).
//!
//! Der erste Agent hält eine Sperre auf `agent.lock` neben `agent.json` und
//! lauscht auf einem lokalen Kanal (Unix: Socket im Laufzeitverzeichnis,
//! Windows: Named Pipe). Ein weiterer Start – etwa über das Startmenü, während der Agent aus
//! dem Autostart schon läuft – meldet sich dort, damit der laufende Agent sein
//! Hauptfenster nach vorn holt, und beendet sich dann.

use std::{fs::File, path::Path, sync::Arc, time::Duration};

use anyhow::{Context, Result};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    sync::Notify,
};
use tracing::{debug, warn};

use crate::config;

const RAISE: &str = "raise";

/// Der laufende (erste) Agent. Die Sperre gilt, solange der Wert lebt.
pub struct Primary {
    _lock: File,
    /// Wird ausgelöst, wenn Remvia erneut gestartet wurde.
    pub raise: Arc<Notify>,
}

/// Sperre holen. `Ok(None)` = es läuft schon ein Agent; der wurde gebeten,
/// sein Fenster zu zeigen.
pub async fn acquire(device_id: &str) -> Result<Option<Primary>> {
    let dir = config::config_path()?
        .parent()
        .context("Konfigurationsverzeichnis unbekannt")?
        .to_path_buf();
    std::fs::create_dir_all(&dir).with_context(|| format!("{} anlegen", dir.display()))?;
    let lock_path = dir.join("agent.lock");
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .with_context(|| format!("{} öffnen", lock_path.display()))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => {
            #[cfg(windows)]
            remvia_input::allow_foreground();
            if let Err(e) = signal(&dir, device_id).await {
                warn!("Laufender Agent nicht erreichbar: {e:#}");
            }
            return Ok(None);
        }
        Err(std::fs::TryLockError::Error(e)) => {
            // Ohne Sperre lieber weiterlaufen als gar nicht starten.
            warn!("{} lässt sich nicht sperren: {e}", lock_path.display());
        }
    }
    let raise = Arc::new(Notify::new());
    if let Err(e) = listen(&dir, device_id, raise.clone()) {
        warn!("Kanal für weitere Starts nicht verfügbar: {e:#}");
    }
    Ok(Some(Primary { _lock: lock, raise }))
}

/// Wie [`acquire`], wartet aber bis zu `timeout` auf die Sperre, ohne den
/// laufenden Agent zu stören (Neustart nach einem Update).
pub async fn acquire_wait(device_id: &str, timeout: Duration) -> Result<Option<Primary>> {
    let lock_path = config::config_path()?
        .parent()
        .context("Konfigurationsverzeichnis unbekannt")?
        .join("agent.lock");
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        let free = match File::options().create(true).truncate(false).write(true).open(&lock_path) {
            Ok(f) => {
                let ok = f.try_lock().is_ok();
                drop(f);
                ok
            }
            Err(_) => true,
        };
        if free {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    acquire(device_id).await
}

/// Eine Anfrage verarbeiten (eine Zeile).
async fn handle<S: tokio::io::AsyncRead + Unpin>(stream: S, raise: &Notify) {
    let mut line = String::new();
    let mut reader = BufReader::new(stream);
    let read = tokio::time::timeout(Duration::from_secs(2), reader.read_line(&mut line)).await;
    if matches!(read, Ok(Ok(_))) && line.trim() == RAISE {
        debug!("Remvia erneut gestartet – Hauptfenster nach vorn");
        raise.notify_one();
    }
}

/// Der Kanal entsteht kurz nach der Sperre; beim gleichzeitigen Start
/// einige Male versuchen.
async fn retry<T, F, Fut>(mut f: F) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = std::io::Result<T>>,
{
    let mut last = None;
    for _ in 0..20 {
        match f().await {
            Ok(v) => return Ok(v),
            Err(e) => last = Some(e),
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err(last.map(Into::into).unwrap_or_else(|| anyhow::anyhow!("keine Verbindung")))
}

/// Socket-Pfade dürfen nur gut 100 Zeichen lang sein, daher nicht neben
/// `agent.json`, sondern im (kurzen) Laufzeit- bzw. Temp-Verzeichnis des
/// Benutzers; die Geräte-ID trennt Benutzer und Konfigurationen.
#[cfg(unix)]
fn socket_path(device_id: &str) -> std::path::PathBuf {
    dirs::runtime_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join(format!("remvia-{device_id}.sock"))
}

#[cfg(unix)]
fn listen(_dir: &Path, device_id: &str, raise: Arc<Notify>) -> Result<()> {
    use tokio::net::UnixListener;
    let path = socket_path(device_id);
    // Wir halten die Sperre: eine vorhandene Datei stammt von einem
    // abgestürzten Agent.
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).with_context(|| format!("{} anlegen", path.display()))?;
    tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((stream, _)) => handle(stream, &raise).await,
                Err(e) => {
                    warn!("{}: {e}", path.display());
                    return;
                }
            }
        }
    });
    Ok(())
}

#[cfg(unix)]
async fn signal(_dir: &Path, device_id: &str) -> Result<()> {
    let path = socket_path(device_id);
    let mut stream = retry(|| tokio::net::UnixStream::connect(&path)).await?;
    stream.write_all(format!("{RAISE}\n").as_bytes()).await?;
    stream.shutdown().await?;
    Ok(())
}

/// Named Pipes sind rechnerweit sichtbar; die Geräte-ID trennt die Benutzer.
#[cfg(windows)]
fn pipe_name(device_id: &str) -> String {
    format!(r"\\.\pipe\remvia-agent-{device_id}")
}

#[cfg(windows)]
fn listen(_dir: &Path, device_id: &str, raise: Arc<Notify>) -> Result<()> {
    use tokio::net::windows::named_pipe::ServerOptions;
    let name = pipe_name(device_id);
    let mut server = ServerOptions::new()
        .first_pipe_instance(true)
        .reject_remote_clients(true)
        .create(&name)
        .with_context(|| format!("{name} anlegen"))?;
    tokio::spawn(async move {
        loop {
            if let Err(e) = server.connect().await {
                warn!("{name}: {e}");
                return;
            }
            let connected = server;
            server = match ServerOptions::new().reject_remote_clients(true).create(&name) {
                Ok(s) => s,
                Err(e) => {
                    warn!("{name}: {e}");
                    handle(connected, &raise).await;
                    return;
                }
            };
            handle(connected, &raise).await;
        }
    });
    Ok(())
}

#[cfg(windows)]
async fn signal(_dir: &Path, device_id: &str) -> Result<()> {
    use tokio::net::windows::named_pipe::ClientOptions;
    let name = pipe_name(device_id);
    let mut client = retry(|| {
        let name = name.clone();
        async move { ClientOptions::new().read(false).write(true).open(&name) }
    })
    .await?;
    client.write_all(format!("{RAISE}\n").as_bytes()).await?;
    client.flush().await?;
    Ok(())
}

#[cfg(not(any(unix, windows)))]
fn listen(_dir: &Path, _device_id: &str, _raise: Arc<Notify>) -> Result<()> {
    Ok(())
}

#[cfg(not(any(unix, windows)))]
async fn signal(_dir: &Path, _device_id: &str) -> Result<()> {
    Ok(())
}
