# Remvia

Selbst gehostete Fernwartung für Windows, Linux und macOS.

> Status: **Prototyp.** Linux (getestet: KDE Plasma, Wayland) mit Bild, Fernsteuerung, Zwischenablage, Dateien und Chat. Windows/macOS: nur Bild, ungetestet.

## Funktionen

**Sitzung (Browser und nativer Client)**
- Bildschirm ansehen und steuern (Maus, Tastatur, Mausrad)
- Monitore umschalten, auch „Alle Monitore“
- Sondertasten (Strg+Alt+Entf, Super, Alt+Tab, …) und Qualitätsstufen
- Zwischenablage abgleichen (abschaltbar) und „Zwischenablage tippen“
- Dateien hoch- und herunterladen, Dateibrowser auf dem Gerät
- Chat; der Benutzer am Gerät kann die Sitzung beenden

**Verbindung**
- **Direkt per WebRTC (P2P)**: Der Server vermittelt nur.
- **Relay über den Server**: wenn keine Direktverbindung klappt, z. B. hinter einem [Cloudflare-Tunnel](docs/CLOUDFLARE.md). Auch das Relay ist Ende-zu-Ende verschlüsselt.
- **Direkt im LAN** ohne Server, mit Gerätesuche.

**Anmeldung am Gerät**
- Bestätigung durch den Benutzer (Standard), mit Sicherheitscode zum Abgleich
- Dauerhaftes Kennwort für unbeaufsichtigten Zugriff
- Einmal-Kennwort für Ad-hoc-Sitzungen, angezeigt im Hauptfenster

**Client** (`remvia-ui`, wird vom Agent gestartet)
- **Dieses Gerät:** ID und Einmal-Kennwort
- **Verbinden:** per ID, im LAN oder per IP, zuletzt verbundene Geräte
- **Adressbuch:** nach Login am Server
- **Einstellungen:** Kennwort, Zugriffsrechte, Upload-Ordner, Server, LAN-Zugriff

**Server**
- Web-Viewer
- Login mit 2FA (TOTP und Wiederherstellungscodes), optional OIDC (z. B. Authentik)
- Adressbuch mit Tags und Online-Status
- Client-Login per Gerätecode
- Verwaltung: Einstellungen, Benutzer, Geräte, Protokoll
- Geräte-Identität per Ed25519-Schlüssel: Beim ersten Kontakt wird der Schlüssel gemerkt, eine fremde Geräte-ID lässt sich danach nicht übernehmen.
- Konfiguration über `.env` und die Web-Oberfläche, siehe [Server einrichten](#server-einrichten)

## Bestandteile

| Verzeichnis | Inhalt |
|---|---|
| `crates/remvia-agent` | Agent auf dem Gerät: Aufnahme, Eingaben, Sitzungen, LAN-Dienst |
| `crates/remvia-ui` | Oberfläche: Hauptfenster, Viewer, Bestätigungsdialog, Sitzungsfenster |
| `crates/remvia-server` | Server: Signaling, Relay, Konten, Adressbuch, Web-Konsole |
| `crates/remvia-core` | Gemeinsame Krypto (Anmeldung, Relay-Verschlüsselung) |
| `crates/remvia-proto` | Gemeinsame Nachrichtentypen |
| `web/` | Web-Oberfläche (reines HTML/JS) |
| `docs/` | [Architektur](docs/ARCHITECTURE.md), [Roadmap](docs/ROADMAP.md), [Cloudflare-Tunnel](docs/CLOUDFLARE.md) |

## Voraussetzungen

- Rust (stable, via [rustup](https://rustup.rs))
- Linux (Debian/Ubuntu):

```bash
sudo apt install libvpx-dev libclang-dev clang libpipewire-0.3-dev
```

## Bauen

```bash
cargo build --release --workspace
```

`remvia-ui` muss im selben Ordner wie `remvia-agent` liegen.

## Server einrichten

### Mit Docker (empfohlen)

```bash
git clone https://github.com/Man-in-Black/remvia.git && cd remvia
cp .env.example .env    # anpassen, mindestens REMVIA_PUBLIC_URL
docker compose up -d --build
docker compose logs remvia | grep Einrichtung
```

- Der Container enthält nur den Server. Agents laufen auf den Geräten selbst.
- Daten (SQLite) liegen im Volume `remvia-data`.
- Der Port ist standardmäßig nur lokal erreichbar (`127.0.0.1:8080`), passend für einen Reverse-Proxy oder Tunnel auf dem Host. Direkt erreichbar mit `REMVIA_PORT=8080` in `.env`.
- **Cloudflare-Tunnel im selben Compose:** Tunnel im Cloudflare-Dashboard anlegen, als Ziel `http://remvia:8080` eintragen, Token als `TUNNEL_TOKEN` in `.env` und `docker compose --profile tunnel up -d`. Details in [docs/CLOUDFLARE.md](docs/CLOUDFLARE.md).
- **Fertiges Image (amd64 und arm64):** GitHub Actions baut bei jedem Push `ghcr.io/man-in-black/remvia:latest`. Bei privatem Repository vorher `docker login ghcr.io` (Token mit `read:packages`), dann `docker compose pull && docker compose up -d`.
- **Ohne Registry-Zugang:** Das Image liegt auch als Datei am Actions-Lauf (`remvia-image-arm64` bzw. `-amd64`):
  `gh run download -n remvia-image-arm64 && gunzip -c remvia-arm64.tar.gz | ssh server docker load`, danach auf dem Server `docker compose up -d`.
- Der Rust-Build braucht einige GB Platz. Auf kleinen Servern besser das fertige Image verwenden statt `--build`.
- **Benutzer per Kommandozeile:** `docker compose exec remvia remvia-server user add NAME --admin`
- **Sicherung:** `docker compose cp remvia:/data/remvia.db ./remvia-backup.db`

Im Container fehlt keine Funktion: Der Server macht nur Signaling, Relay und Konten über HTTP und WebSocket. UDP oder Host-Netzwerk braucht er nicht. Die LAN-Suche läuft zwischen den Geräten.

### Ohne Docker

```bash
cp .env.example .env    # anpassen
./target/release/remvia-server
```

Beim ersten Start schreibt der Server einen Einrichtungslink ins Log
(`…/login.html?token=…`). Darüber legen Sie den ersten Admin samt 2FA an.

- **Konfiguration:** Kommandozeile > `.env`/Umgebung > Standard. Was zur Laufzeit änderbar ist, lässt sich zusätzlich unter **Verwaltung → Einstellungen** setzen. Dort gesetzte Werte haben Vorrang und gelten sofort.
- **Nur beim Start:** Listen-Adresse, TLS, Daten- und Web-Verzeichnis.
- **Notfall-Zugang:**

```bash
./target/release/remvia-server user add NAME --admin
```

```bash
./target/release/remvia-server user reset2fa NAME
```

- **Im Internet:** hinter einem [Cloudflare-Tunnel](docs/CLOUDFLARE.md) oder Reverse-Proxy, oder mit eigenem TLS über `--tls-cert`/`--tls-key`.

## Agent und Client

```bash
./target/release/remvia-agent --server https://remote.example.org
```

Das öffnet das Hauptfenster. Die Server-Adresse wird gespeichert und lässt sich
dort ändern. Ohne grafische Sitzung oder mit `--no-window` gibt es kein
Hauptfenster und kein Einmal-Kennwort. Schließen des Hauptfensters beendet den
Agent.

Für ein selbst signiertes Server-Zertifikat zusätzlich `--ca-cert ca.pem`.
Weitere Optionen:

- `--view-only`: keine Steuerung
- `--max-width 0`: keine Verkleinerung
- `--test-pattern`: Testbild statt Bildschirm

Ohne Fenster lassen sich die Einstellungen auch per Kommandozeile ändern:

```bash
remvia-agent status
remvia-agent set-password
remvia-agent configure --confirm false --clipboard true --files true --lan true
```

Unter Linux fragt der Desktop beim ersten Mal nach Bildschirmfreigabe und
Fernsteuerung. Die Freigabe wird gespeichert
(`~/.config/remvia/remotedesktop-restore-token`). Für „Alle Monitore“ im
Freigabedialog alle Bildschirme auswählen.

## Sicherheit

- **Ende-zu-Ende:** Bild, Eingaben, Zwischenablage, Dateien und Chat laufen per WebRTC (DTLS) oder als Relay (ECDH P-256 + AES-256-GCM, Rahmenzähler gegen Wiederholung). Der Server leitet beim Relay nur verschlüsselte Rahmen weiter.
- **Kennwörter verlassen den Viewer nie.** Er beweist seine Kenntnis per HMAC über eine Zufallszahl und die Fingerabdrücke beider Seiten. Bei WebRTC sind das die DTLS-Fingerabdrücke, beim Relay die der ECDH-Schlüssel. Ein manipulierter Server fällt dadurch auf.
- **Sicherheitscode bei Bestätigung:** Browser bzw. Client und Gerät zeigen denselben 6-stelligen Code.
- **Server-Login ersetzt nicht die Anmeldung am Gerät.** Auch ein kompromittierter Server kann keine Geräte übernehmen.
- **Brute-Force-Schutz:**
  - 3 Fehlversuche je Sitzung.
  - Höchstens 10 Fehlversuche je 10 Minuten pro Gerät, danach ist die Kennwort-Anmeldung gesperrt.
  - Login-Bremse je IP am Server.
- **Gespeicherte Geheimnisse:**
  - Geräte-Kennwort nur als PBKDF2-Ableitung (600 000 Runden).
  - Server-Kennwörter als Argon2id-Hash.
  - Der Client merkt sich auf Wunsch nur den abgeleiteten Schlüssel, nie das Kennwort.
- **Webseite:**
  - Cookies mit HttpOnly, SameSite=Lax und Secure (bei HTTPS).
  - Origin-Prüfung bei ändernden Anfragen.
  - Content-Security-Policy.
- **Uploads:** Hochgeladene Dateien landen nur im Upload-Ordner, Dateinamen werden bereinigt.
