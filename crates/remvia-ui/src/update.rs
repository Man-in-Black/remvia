//! Self-Update über die GitHub-Releases.
//!
//! - Prüfen: `remvia-ui check-update` (vom Agent aufgerufen) liest das
//!   neueste Release und sucht das Paket, das zu dieser Installation passt.
//! - Installieren: aus dem Hauptfenster ([`install`]). Das Paket wird
//!   heruntergeladen, gegen den SHA-256 aus dem Release geprüft und je nach
//!   Installationsart eingespielt:
//!   - Windows: Installer still ausführen (beendet Remvia und startet es neu),
//!   - Linux (.deb unter /usr/lib/remvia): `pkexec apt-get install`,
//!   - Linux (tar.gz, z. B. ~/.local/lib/remvia): Programmdateien ersetzen,
//!   - macOS: Remvia.app aus dem DMG austauschen.
//!
//!   Danach startet der Agent neu ([`Done::Restart`]).

use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use remvia_proto::{UpdateAsset, UpdateInfo};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::http::tls;

/// Neuestes Release (ohne Vorabversionen und Entwürfe).
const LATEST: &str = "https://api.github.com/repos/Man-in-Black/remvia/releases/latest";
/// Zum Testen: andere Adresse für die Release-Abfrage.
const URL_ENV: &str = "REMVIA_UPDATE_URL";

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Wie Remvia auf diesem Rechner installiert ist.
#[derive(Debug, Clone, PartialEq)]
pub enum Install {
    WindowsSetup { all_users: bool },
    Deb,
    Tarball { dir: PathBuf },
    MacApp { bundle: PathBuf },
    /// Selbst gebaut o. Ä.: nur Hinweis und Link.
    Manual,
}

/// Was nach dem Installieren passiert.
pub enum Done {
    /// Programmdateien sind ersetzt: Agent neu starten.
    Restart,
    /// Der Installer läuft und startet Remvia selbst neu.
    InstallerRunning,
}

fn arch() -> &'static str {
    match std::env::consts::ARCH {
        "aarch64" => "arm64",
        a => a,
    }
}

/// Verzeichnis mit remvia-agent und remvia-ui.
fn exe_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let exe = exe.canonicalize().unwrap_or(exe);
    exe.parent().map(Path::to_path_buf)
}

pub fn install_kind() -> Install {
    let Some(dir) = exe_dir() else { return Install::Manual };
    if cfg!(target_os = "windows") {
        let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
        let all_users = !local.is_some_and(|l| dir.starts_with(l));
        return Install::WindowsSetup { all_users };
    }
    if cfg!(target_os = "macos") {
        // …/Remvia.app/Contents/MacOS/remvia-ui
        return match dir.ancestors().find(|p| p.extension().is_some_and(|e| e == "app")) {
            Some(b) => Install::MacApp { bundle: b.to_path_buf() },
            None => Install::Manual,
        };
    }
    if cfg!(target_os = "linux") {
        if dir == Path::new("/usr/lib/remvia") {
            return Install::Deb;
        }
        if dir.join("remvia-agent").exists() && writable(&dir) {
            return Install::Tarball { dir };
        }
    }
    Install::Manual
}

fn writable(dir: &Path) -> bool {
    let probe = dir.join(".remvia-update-test");
    let ok = std::fs::write(&probe, b"").is_ok();
    let _ = std::fs::remove_file(&probe);
    ok
}

/// Name des Release-Pakets für diese Installation.
pub fn asset_name(kind: &Install, version: &str) -> Option<String> {
    let arch = arch();
    Some(match kind {
        Install::WindowsSetup { .. } if arch == "x86_64" => "remvia-windows-x64-setup.exe".into(),
        Install::Deb => {
            let deb_arch = if arch == "x86_64" { "amd64" } else { arch };
            format!("remvia_{version}_{deb_arch}.deb")
        }
        Install::Tarball { .. } => format!("remvia-linux-{arch}.tar.gz"),
        Install::MacApp { .. } => format!("remvia-macos-{arch}.dmg"),
        _ => return None,
    })
}

/// „0.2.10“ > „0.2.9“. Vorabversionen („1.0.0-rc1“) gelten nie als neuer.
pub fn is_newer(candidate: &str, current: &str) -> bool {
    fn parse(v: &str) -> Option<Vec<u64>> {
        v.trim().trim_start_matches('v').split('.').map(|p| p.parse().ok()).collect()
    }
    match (parse(candidate), parse(current)) {
        (Some(a), Some(b)) => {
            let n = a.len().max(b.len());
            let pad = |v: Vec<u64>| v.into_iter().chain(std::iter::repeat(0)).take(n).collect::<Vec<_>>();
            pad(a) > pad(b)
        }
        _ => false,
    }
}

/// Release-JSON → Update, falls neuer als `current`.
pub fn from_release(v: &Value, current: &str, kind: &Install) -> Result<Option<UpdateInfo>, String> {
    let tag = v["tag_name"].as_str().ok_or("Antwort ohne Versionsnummer")?;
    let version = tag.trim_start_matches('v').to_string();
    if !is_newer(&version, current) {
        return Ok(None);
    }
    let wanted = asset_name(kind, &version);
    let asset = v["assets"].as_array().into_iter().flatten().find_map(|a| {
        let name = a["name"].as_str()?;
        if Some(name) != wanted.as_deref() {
            return None;
        }
        Some(UpdateAsset {
            name: name.into(),
            url: a["browser_download_url"].as_str()?.into(),
            size: a["size"].as_u64().unwrap_or(0),
            sha256: a["digest"].as_str().and_then(|d| d.strip_prefix("sha256:")).map(str::to_ascii_lowercase),
        })
    });
    Ok(Some(UpdateInfo { version, notes_url: v["html_url"].as_str().unwrap_or_default().into(), asset }))
}

fn http() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_global(Some(Duration::from_secs(30 * 60)))
        .user_agent(concat!("remvia/", env!("CARGO_PKG_VERSION")))
        .tls_config(tls())
        .build()
        .into()
}

pub fn check() -> Result<Option<UpdateInfo>, String> {
    let url = std::env::var(URL_ENV).unwrap_or_else(|_| LATEST.into());
    let mut res = http()
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .call()
        .map_err(|e| format!("GitHub nicht erreichbar: {e}"))?;
    let status = res.status();
    if status.as_u16() == 404 {
        return Ok(None); // noch kein Release
    }
    if !status.is_success() {
        return Err(format!("GitHub antwortet mit {status}"));
    }
    let v: Value = res.body_mut().read_json().map_err(|e| format!("Ungültige Antwort: {e}"))?;
    from_release(&v, VERSION, &install_kind())
}

/// `remvia-ui check-update`: Ergebnis als JSON-Zeile auf stdout.
pub fn run_check() -> i32 {
    use remvia_proto::UiLine as Line;
    match check() {
        Ok(Some(info)) => {
            crate::dialogs::emit(&Line::Update(info));
            0
        }
        Ok(None) => 0,
        Err(e) => {
            crate::dialogs::emit(&Line::Result { ok: false, message: e });
            1
        }
    }
}

/// Erlaubte Download-Adressen für Release-Pakete (im Normalbetrieb nur GitHub).
fn is_allowed_download_url(url: &str) -> bool {
    if !url.starts_with("https://") {
        return false;
    }
    if std::env::var_os(URL_ENV).is_some() {
        return true;
    }
    url.starts_with("https://github.com/Man-in-Black/remvia/")
        || url.starts_with("https://objects.githubusercontent.com/")
        || url.starts_with("https://release-assets.githubusercontent.com/")
}

/// Privates Arbeitsverzeichnis für den Update-Download (unter Unix Modus 0700,
/// nicht im für alle beschreibbaren `/tmp` unter festem Namen).
fn prepare_update_dir(version: &str) -> Result<PathBuf, String> {
    let base = dirs::cache_dir()
        .map(|d| d.join("remvia").join("updates"))
        .unwrap_or_else(|| std::env::temp_dir().join("remvia-updates"));
    std::fs::create_dir_all(&base).map_err(|e| format!("{}: {e}", base.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700));
    }
    let clean_ver: String = version
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .collect();
    let dir = base.join(format!("v{clean_ver}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    Ok(dir)
}

/// Lädt das Paket nach `dir` und prüft Größe und SHA-256 (Pflicht).
fn download(asset: &UpdateAsset, dir: &Path, progress: &dyn Fn(f32)) -> Result<PathBuf, String> {
    if !is_allowed_download_url(&asset.url) {
        return Err("Download-Adresse nicht erlaubt (nur GitHub über HTTPS)".into());
    }
    let want = asset
        .sha256
        .as_deref()
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or("Release liefert keine gültige SHA-256-Prüfsumme – Update abgebrochen")?;
    if asset.name.is_empty() || asset.name.contains(['/', '\\']) || asset.name.contains("..") {
        return Err("Ungültiger Paketname im Release".into());
    }
    let mut res = http().get(&asset.url).call().map_err(|e| format!("Download fehlgeschlagen: {e}"))?;
    if !res.status().is_success() {
        return Err(format!("Download fehlgeschlagen ({})", res.status()));
    }
    let total = match asset.size {
        0 => res.body().content_length().unwrap_or(0),
        n => n,
    };
    let path = dir.join(&asset.name);
    let mut file = std::fs::File::create(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut reader = res.body_mut().with_config().limit(1 << 30).reader();
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut done = 0u64;
    loop {
        let n = reader.read(&mut buf).map_err(|e| format!("Download abgebrochen: {e}"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        file.write_all(&buf[..n]).map_err(|e| format!("{}: {e}", path.display()))?;
        done += n as u64;
        if total > 0 {
            progress(done as f32 / total as f32);
        }
    }
    file.sync_all().map_err(|e| format!("{}: {e}", path.display()))?;
    if asset.size > 0 && done != asset.size {
        return Err(format!("Download unvollständig ({done} von {} Bytes)", asset.size));
    }
    let got = hex::encode(hasher.finalize());
    if got != want {
        let _ = std::fs::remove_file(&path);
        return Err("Prüfsumme des Downloads stimmt nicht – Update abgebrochen".into());
    }
    Ok(path)
}

fn run(cmd: &mut Command, what: &str) -> Result<(), String> {
    crate::store::hide_console(cmd);
    let out = cmd.output().map_err(|e| format!("{what}: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let err = String::from_utf8_lossy(&out.stderr);
    let last = err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
    Err(format!("{what} fehlgeschlagen ({}){}", out.status, if last.is_empty() { String::new() } else { format!(": {last}") }))
}

/// Lädt das Update und spielt es ein. Blockiert – nur im Hintergrund aufrufen.
pub fn install(info: &UpdateInfo, progress: &dyn Fn(f32)) -> Result<Done, String> {
    install_as(install_kind(), info, progress)
}

fn install_as(kind: Install, info: &UpdateInfo, progress: &dyn Fn(f32)) -> Result<Done, String> {
    let asset = info.asset.as_ref().ok_or("Für diese Installation gibt es kein passendes Paket")?;
    let dir = prepare_update_dir(&info.version)?;
    let file = download(asset, &dir, progress)?;
    match kind {
        Install::WindowsSetup { all_users } => {
            // Über `cmd /C start`, damit der Installer nicht als Kindprozess
            // von Remvia gilt: Er beendet Remvia samt Prozessbaum.
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                let mode = if all_users { "/ALLUSERS" } else { "/CURRENTUSER" };
                let line = format!(
                    "\"start \"\" \"{}\" /SILENT /SUPPRESSMSGBOXES /NORESTART /SP- {mode} /restart=1\"",
                    file.display()
                );
                let mut cmd = Command::new("cmd");
                cmd.arg("/C").raw_arg(line);
                crate::store::hide_console(&mut cmd);
                cmd.spawn().map_err(|e| format!("Installer konnte nicht gestartet werden: {e}"))?;
            }
            #[cfg(not(windows))]
            let _ = all_users;
            Ok(Done::InstallerRunning)
        }
        Install::Deb => {
            // Paketverwaltung braucht Root: pkexec fragt nach dem Kennwort.
            let res = run(
                Command::new("pkexec").args(["apt-get", "install", "-y", "--allow-downgrades"]).arg(&file),
                "Installation (apt-get)",
            );
            if let Err(e) = res {
                if !Path::new("/usr/bin/apt-get").exists() {
                    run(Command::new("pkexec").args(["dpkg", "-i"]).arg(&file), "Installation (dpkg)")?;
                } else {
                    return Err(e);
                }
            }
            Ok(Done::Restart)
        }
        Install::Tarball { dir: target } => {
            run(Command::new("tar").arg("-xzf").arg(&file).arg("-C").arg(&dir), "Entpacken")?;
            for name in ["remvia-agent", "remvia-ui"] {
                let src = dir.join("remvia").join(name);
                if !src.exists() {
                    return Err(format!("{name} fehlt im Paket"));
                }
                // Daneben kopieren und dann ersetzen: laufende Programme
                // behalten ihre (alte) Datei.
                let tmp = target.join(format!("{name}.neu"));
                std::fs::copy(&src, &tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755));
                }
                std::fs::rename(&tmp, target.join(name)).map_err(|e| format!("{name} ersetzen: {e}"))?;
            }
            Ok(Done::Restart)
        }
        Install::MacApp { bundle } => {
            let mnt = dir.join("mnt");
            run(
                Command::new("hdiutil").args(["attach", "-nobrowse", "-readonly", "-mountpoint"]).arg(&mnt).arg(&file),
                "DMG einbinden",
            )?;
            let new = bundle.with_extension("app.neu");
            let _ = std::fs::remove_dir_all(&new);
            let copied = run(Command::new("ditto").arg(mnt.join("Remvia.app")).arg(&new), "Kopieren");
            let _ = run(Command::new("hdiutil").args(["detach", "-quiet"]).arg(&mnt), "DMG auswerfen");
            copied?;
            let old = bundle.with_extension("app.alt");
            let _ = std::fs::remove_dir_all(&old);
            std::fs::rename(&bundle, &old).map_err(|e| format!("{}: {e}", bundle.display()))?;
            if let Err(e) = std::fs::rename(&new, &bundle) {
                let _ = std::fs::rename(&old, &bundle);
                return Err(format!("{}: {e}", bundle.display()));
            }
            let _ = std::fs::remove_dir_all(&old);
            Ok(Done::Restart)
        }
        Install::Manual => Err("Diese Installation lässt sich nicht automatisch aktualisieren".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn versions() {
        assert!(is_newer("0.2.6", "0.2.5"));
        assert!(is_newer("v0.2.10", "0.2.9"));
        assert!(is_newer("1.0", "0.9.9"));
        assert!(!is_newer("0.2.5", "0.2.5"));
        assert!(!is_newer("0.2.4", "0.2.5"));
        assert!(!is_newer("0.3.0-rc1", "0.2.5"));
        assert!(!is_newer("0.2.5.0", "0.2.5"));
    }

    fn release() -> Value {
        json!({
            "tag_name": "v0.3.0",
            "html_url": "https://github.com/Man-in-Black/remvia/releases/tag/v0.3.0",
            "assets": [
                { "name": "remvia-linux-x86_64.tar.gz", "size": 10, "browser_download_url": "https://example.org/a.tgz",
                  "digest": "sha256:ABCDEF" },
                { "name": "remvia_0.3.0_amd64.deb", "size": 20, "browser_download_url": "https://example.org/a.deb" },
                { "name": "remvia-windows-x64-setup.exe", "size": 30, "browser_download_url": "https://example.org/s.exe" }
            ]
        })
    }

    #[test]
    fn picks_matching_asset() {
        if arch() != "x86_64" {
            return;
        }
        let tar = Install::Tarball { dir: "/tmp".into() };
        let u = from_release(&release(), "0.2.5", &tar).unwrap().unwrap();
        assert_eq!(u.version, "0.3.0");
        let a = u.asset.unwrap();
        assert_eq!(a.name, "remvia-linux-x86_64.tar.gz");
        assert_eq!(a.sha256.as_deref(), Some("abcdef"));

        let deb = from_release(&release(), "0.2.5", &Install::Deb).unwrap().unwrap();
        assert_eq!(deb.asset.unwrap().url, "https://example.org/a.deb");

        let win = from_release(&release(), "0.2.5", &Install::WindowsSetup { all_users: false }).unwrap().unwrap();
        assert_eq!(win.asset.unwrap().name, "remvia-windows-x64-setup.exe");

        // Unbekannte Installation: nur Hinweis.
        let man = from_release(&release(), "0.2.5", &Install::Manual).unwrap().unwrap();
        assert!(man.asset.is_none());
    }

    /// Lädt das echte Linux-Paket eines Releases und spielt es in ein
    /// Testverzeichnis ein (Netzwerk):
    /// `REMVIA_TEST_RELEASE=v0.2.5 cargo test -p remvia-ui -- --ignored tarball`
    #[test]
    #[ignore]
    #[allow(deprecated)]
    fn tarball_install_from_github() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let tag = std::env::var("REMVIA_TEST_RELEASE").unwrap_or_else(|_| "v0.2.5".into());
        let mut res = http()
            .get(&format!("https://api.github.com/repos/Man-in-Black/remvia/releases/tags/{tag}"))
            .call()
            .unwrap();
        let v: Value = res.body_mut().read_json().unwrap();
        let target = std::env::temp_dir().join(format!("remvia-tarball-test-{}", std::process::id()));
        std::fs::create_dir_all(&target).unwrap();
        for f in ["remvia-agent", "remvia-ui"] {
            std::fs::write(target.join(f), b"alt").unwrap();
        }
        let kind = Install::Tarball { dir: target.clone() };
        let info = from_release(&v, "0.0.1", &kind).unwrap().unwrap();
        let asset = info.asset.clone().unwrap();
        assert!(asset.sha256.is_some(), "Release liefert keinen SHA-256");
        let last = std::sync::Mutex::new(0.0f32);
        let done = install_as(kind, &info, &|f| *last.lock().unwrap() = f).unwrap();
        assert!(matches!(done, Done::Restart));
        assert!(*last.lock().unwrap() >= 1.0);
        for f in ["remvia-agent", "remvia-ui"] {
            let len = std::fs::metadata(target.join(f)).unwrap().len();
            assert!(len > 1_000_000, "{f} nicht ersetzt ({len} Bytes)");
        }
        // Falsche Prüfsumme → Abbruch.
        let mut bad = info.clone();
        bad.asset.as_mut().unwrap().sha256 = Some("00".repeat(32));
        let err = install_as(Install::Tarball { dir: target.clone() }, &bad, &|_| {}).err().unwrap();
        assert!(err.contains("Prüfsumme"), "{err}");
        let _ = std::fs::remove_dir_all(&target);
    }

    #[test]
    fn current_is_not_an_update() {
        assert!(from_release(&release(), "0.3.0", &Install::Deb).unwrap().is_none());
    }

    #[test]
    fn download_url_and_sha256_required() {
        assert!(is_allowed_download_url("https://github.com/Man-in-Black/remvia/releases/download/v0.3.0/a.deb"));
        assert!(is_allowed_download_url("https://objects.githubusercontent.com/github-production-release-asset/foo"));
        assert!(!is_allowed_download_url("http://github.com/Man-in-Black/remvia/releases/download/v0.3.0/a.deb"));
        assert!(!is_allowed_download_url("https://evil.example.org/a.deb"));

        let missing_sha = UpdateAsset {
            name: "remvia.deb".into(),
            url: "https://github.com/Man-in-Black/remvia/releases/download/v0.3.0/remvia.deb".into(),
            size: 10,
            sha256: None,
        };
        let err = download(&missing_sha, &std::env::temp_dir(), &|_| {}).err().unwrap();
        assert!(err.contains("SHA-256"), "{err}");
    }
}
