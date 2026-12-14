# Remvia

Selbst gehostete Fernwartung für Windows, Linux, macOS und Android.

> Status: **Prototyp.**
> - Linux (getestet: KDE Plasma, Wayland): Bild, Fernsteuerung, Zwischenablage, Dateien und Chat.
> - Windows und macOS: Bild (alle Monitore) und Fernsteuerung umgesetzt; bisher nur per Cross-Check kompiliert, nicht auf echter Hardware getestet.
> - Android (getestet im Emulator, Android 15): App als Viewer und als fernwartbares Gerät.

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
| `crates/remvia-agent` | Agent auf dem Gerät: Aufnahme, Eingaben, Sitzungen, LAN-Dienst (Programm und Bibliothek) |
| `crates/remvia-ui` | Oberfläche: Hauptfenster, Viewer, Bestätigungsdialog, Sitzungsfenster |
| `crates/remvia-client` | Viewer-Kern: Signaling, WebRTC/Relay, VP8-Decoder (Desktop und Android) |
| `crates/remvia-input` | Tastencodes und Eingaben für Windows (SendInput) und macOS (CGEvent) |
| `crates/remvia-android` | Native Bibliothek der Android-App (JNI) |
| `android/` | Android-App (Kotlin, Jetpack Compose) |
| `crates/remvia-server` | Server: Signaling, Relay, Konten, Adressbuch, Web-Konsole |
| `crates/remvia-core` | Gemeinsame Krypto (Anmeldung, Relay-Verschlüsselung) |
| `crates/remvia-proto` | Gemeinsame Nachrichtentypen |
| `web/` | Web-Oberfläche (reines HTML/JS) |
| `docs/` | [Architektur](docs/ARCHITECTURE.md), [Roadmap](docs/ROADMAP.md), [Cloudflare-Tunnel](docs/CLOUDFLARE.md) |

## Fertige Pakete

GitHub Actions baut bei jedem Push (Workflow „Clients“):

| Artefakt | Inhalt |
|---|---|
| `remvia-windows-x64` | Installer `remvia-windows-x64-setup.exe` und ZIP zum Entpacken |
| `remvia-macos-arm64`, `remvia-macos-x86_64` | `Remvia.app` als DMG (ad-hoc signiert) |
| `remvia-linux-x86_64` | Debian-Paket `remvia_<version>_amd64.deb` und `remvia-linux-x86_64.tar.gz` |
| `remvia-android` | `remvia-android.apk` (arm64 und x86_64) |

Download z. B. mit `gh run download -n remvia-windows-x64`. Bei Tags `v*` landen die Pakete zusätzlich im GitHub-Release.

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
Hauptfenster und kein Einmal-Kennwort.

Remvia legt ein Symbol im Infobereich an (Linux: StatusNotifierItem, z. B.
KDE oder GNOME mit AppIndicator-Erweiterung). Schließen des Hauptfensters (X)
minimiert dorthin; Remvia bleibt erreichbar. Öffnen per Klick auf das Symbol,
ganz beenden über dessen Menü oder **Einstellungen → Programm → Beenden**.
Dort lässt sich das abschalten (dann beendet Schließen den Agent) und
„Minimiert starten“ für den Autostart einschalten.

Remvia sucht regelmäßig im neuesten GitHub-Release nach einer neuen Version
und zeigt sie im Hauptfenster und am Symbol an. „Jetzt aktualisieren“ lädt das
passende Paket, prüft dessen SHA-256 und installiert es: unter Windows über den
Installer (still), unter Linux als `.deb` (fragt per `pkexec` nach
Administratorrechten) bzw. durch Ersetzen der Dateien bei der `tar.gz`-
Installation, unter macOS durch Austausch von `Remvia.app`. Danach startet
Remvia neu.

Pro Benutzer läuft nur ein Agent. Ein weiterer Start, etwa über das Startmenü,
während der Agent aus dem Autostart schon läuft, holt dessen Hauptfenster nach
vorn und beendet sich gleich wieder. Unterbefehle wie `status` sind davon
ausgenommen.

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
remvia-agent configure --close-to-tray true --start-minimized false --auto-update true
```

Unter Linux fragt der Desktop beim ersten Mal nach Bildschirmfreigabe und
Fernsteuerung. Die Freigabe wird gespeichert
(`~/.config/remvia/remotedesktop-restore-token`). Für „Alle Monitore“ im
Freigabedialog alle Bildschirme auswählen.

### Linux

Debian/Ubuntu (ab Ubuntu 24.04 bzw. Debian 13):

```bash
sudo apt install ./remvia_<version>_amd64.deb
```

Andere Distributionen: `remvia-linux-x86_64.tar.gz` entpacken und
`remvia/install.sh` ausführen (installiert ohne Root nach `~/.local`, mit
`--autostart` zusätzlich in den Autostart). Gebraucht werden glibc ab 2.39,
PipeWire ab 1.0 und xdg-desktop-portal mit dem Backend des Desktops (z. B.
`xdg-desktop-portal-kde` oder `-gnome`). libvpx ist eingebaut.

Danach „Remvia“ im Anwendungsmenü starten. Für den Start bei der Anmeldung
den Eintrag in den Autostart aufnehmen (KDE: Systemeinstellungen → Autostart).

### Windows

`remvia-windows-x64-setup.exe` ausführen (ab Windows 10 1809). Der Installer
fragt, ob Remvia nur für den eigenen Benutzer oder für alle Benutzer
installiert werden soll. Updates lassen sich einfach darüber installieren;
laufende Instanzen beendet der Installer vorher. Der Installer ist nicht
signiert, daher warnt SmartScreen beim ersten Start: „Weitere Informationen“ →
„Trotzdem ausführen“.

**Für alle Benutzer (Administratorrechte, empfohlen für unbeaufsichtigten
Zugriff):** Remvia läuft als Windows-Dienst „Remvia“ und ist auch nach einem
Neustart ohne Anmeldung erreichbar. Sperr- und Anmeldebildschirm,
UAC-Abfragen und Strg+Alt+Entf lassen sich fernbedienen, und die Verbindung
bleibt beim An- und Abmelden oder beim Benutzerwechsel bestehen.

- Der Dienst übernimmt bei der Installation die Konfiguration des
  installierenden Benutzers (Geräte-ID, Kennwort, Server). Sie liegt danach
  unter `%ProgramData%\Remvia\agent.json`, die Logs unter `logs\`; nur SYSTEM
  und Administratoren haben Zugriff.
  Die Deinstallation entfernt den Dienst und diesen Ordner.
- Fenster, Infobereich und Einmal-Kennwort erscheinen für den an der Konsole
  angemeldeten Benutzer. Einstellungen dürfen dort nur Administratoren ändern.
- Ist niemand angemeldet, gibt es weder Bestätigung am Gerät noch
  Einmal-Kennwort; dann ist der Zugang nur mit dem dauerhaften Kennwort
  möglich. Auch die Dateiübertragung braucht einen angemeldeten Benutzer:
  Dateien werden mit dessen Rechten gelesen und geschrieben, Uploads landen in
  seinem `Downloads\Remvia`.
- Updates aus dem Hauptfenster installieren für alle Benutzer und fragen daher
  nach Administratorrechten; der Installer startet den Dienst danach neu.
- Der Dienst sieht nur die Konsole, nicht die Bildschirme von RDP-Sitzungen.
- Verwaltung von Hand (als Administrator): `remvia-agent.exe service install`
  bzw. `service uninstall`. Die übrigen Unterbefehle (`set-password`,
  `configure`, `status`) wirken bei laufendem Dienst auf dessen Konfiguration;
  danach den Dienst neu starten (`net stop Remvia` und `net start Remvia`).

**Nur für den eigenen Benutzer (ohne Administratorrechte):** Installation nach
`%LOCALAPPDATA%\Programs\Remvia`, Startmenü-Eintrag und auf Wunsch Autostart
bei der Anmeldung.

Ohne Installation: ZIP entpacken und `remvia-agent.exe` starten;
`remvia-ui.exe` muss daneben liegen. Aus einer Konsole gestartet, erscheinen
Log und Unterbefehle (`remvia-agent.exe status`) dort.

- Als Benutzerprozess: Aufnahme per Windows Graphics Capture, Eingaben per
  `SendInput`. Fenster mit Administratorrechten (UAC-Dialog, Task-Manager als
  Admin) lassen sich nicht bedienen, Strg+Alt+Entf löst keinen
  Sicherheitsdialog aus, und Sperr- bzw. Anmeldebildschirm lassen sich nicht
  bedienen. Der Viewer bekommt dann einen Hinweis; nach der Anmeldung am Gerät
  startet die Aufnahme neu. Das alles kann nur der Dienst (Installation für
  alle Benutzer).
- Als Dienst: Aufnahme per DXGI Desktop Duplication (Ersatz: GDI) im Helfer,
  der als SYSTEM in der Konsolen-Sitzung läuft und dem jeweils aktiven Desktop
  folgt.

Selbst bauen: libvpx über vcpkg (`vcpkg install libvpx:x64-windows-static-md`),
dann `VPX_LIB_DIR` (Ordner mit `libvpx.lib`), `VPX_INCLUDE_DIR`, `VPX_VERSION`
und `VPX_STATIC=1` setzen, LLVM für bindgen installieren. Siehe
`.github/workflows/clients.yml`. Den Installer baut Inno Setup 6 aus
`packaging/windows/remvia.iss`.

### macOS

DMG öffnen, `Remvia.app` auf „Applications“ ziehen und starten (ab macOS
12.3; `arm64` für Apple-Chips, `x86_64` für Intel). Beim ersten
Start fragt macOS nach zwei Freigaben unter **Systemeinstellungen →
Datenschutz & Sicherheit**:

- **Bildschirmaufnahme** – für das Bild. Danach Remvia neu starten.
- **Bedienungshilfen** – für Maus und Tastatur.

Die App ist nur ad-hoc signiert und nicht notarisiert. Beim ersten Öffnen
blockiert macOS sie daher. Dann unter **Systemeinstellungen → Datenschutz &
Sicherheit** „Dennoch öffnen“ wählen (bis macOS 14 auch per Rechtsklick →
„Öffnen“). Nach einem Update müssen die Freigaben ggf. neu erteilt werden.

Selbst bauen: `scripts/build-libvpx.sh macos-arm64 <libvpx-quellen> <prefix>`,
dann wie unter Windows `VPX_*` setzen, `cargo build --release` und
`scripts/macos-bundle.sh target/release Remvia.app`, für das DMG
`scripts/macos-dmg.sh Remvia.app Remvia.dmg`. Die Icons erzeugt
`packaging/make-icons.py` aus der Logo-Geometrie.

### Android

`remvia-android.apk` installieren (Installation aus unbekannten Quellen
erlauben). Die App hat drei Bereiche:

- **Dieses Gerät:** ID und Einmal-Kennwort. „Freigabe starten“ gibt den
  Bildschirm frei (einmal bestätigen, dabei „Gesamter Bildschirm“ wählen);
  die Freigabe läuft als Vordergrunddienst weiter, bis sie beendet wird.
  Für Eingaben die Bedienungshilfe „Remvia Fernsteuerung“ aktivieren.
  Zugriffsanfragen erscheinen als Dialog bzw. Benachrichtigung mit
  Sicherheitscode, laufende Sitzungen mit Chat und „Sitzung beenden“.
- **Verbinden:** ein anderes Gerät per ID (mit Kennwort oder Bestätigung),
  im LAN oder aus dem Adressbuch steuern. Tippen = Klick, Doppeltippen =
  Doppelklick, lange drücken = Rechtsklick, Ziehen = Ziehen mit gedrückter
  Taste, zwei Finger = Mausrad, Spreizen = Zoom. Leiste mit Tastatur,
  Sondertasten, Bildschirmwahl, Qualität, Einfügen und Chat.
- **Einstellungen:** Server, Name als Techniker, Anmeldung am Server
  (Gerätecode), Zugriffsrechte und dauerhaftes Kennwort für dieses Gerät.

Grenzen von Android: Eingaben gehen nur über die Bedienungshilfe, also als
Tippen und Wischen; rechte Maustaste/Escape = „Zurück“, mittlere Taste/Windows
= „Startbildschirm“; Text wird direkt ins fokussierte Feld geschrieben (Desktop-
und Web-Viewer schicken dafür bei Android-Geräten Zeichen statt Tastencodes).
Die Zwischenablage geht nur vom Techniker zum Gerät. Dateiübertragung bietet
die App als Viewer noch nicht an.

Selbst bauen (Android-SDK, NDK r27, JDK 17):

```bash
scripts/build-libvpx.sh android-arm64 libvpx-1.15.0 ~/vpx/arm64-v8a
```

```bash
ANDROID_NDK_HOME=… VPX_ANDROID=~/vpx scripts/build-android-libs.sh release arm64-v8a
```

```bash
cd android && ./gradlew assembleRelease
```

Ohne Signaturschlüssel wird die APK mit dem Debug-Schlüssel signiert. Für
eigene Releases in GitHub die Secrets `ANDROID_KEYSTORE_BASE64`,
`ANDROID_KEYSTORE_PASSWORD`, `ANDROID_KEY_ALIAS` und `ANDROID_KEY_PASSWORD`
setzen – sonst lassen sich Updates nicht über eine bestehende Installation
spielen.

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

## Mitwirkende

- **Sascha Jelinek** ([Man-in-Black](https://github.com/Man-in-Black)) – Autor & Maintainer
- **Claude** (Anthropic) – Co-Autor
- **Antigravity** (Google DeepMind) – Co-Autor

## Lizenz

Remvia steht unter der [Apache License 2.0](LICENSE).

Die eingebettete Schrift [Inter](https://rsms.me/inter/) steht unter der SIL Open Font License 1.1 ([Lizenztext](crates/remvia-ui/assets/fonts/Inter-LICENSE.txt)). Kopien liegen für die Weboberfläche in `web/fonts` und für die Android-App in `android/app/src/main/res/font`.
