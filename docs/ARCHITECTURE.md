# Architektur

## Überblick

```
 ┌────────────────────────┐    WebSocket /ws/agent     ┌──────────────────┐
 │ remvia-agent           │ ◄────────────────────────► │ remvia-server    │
 │  + remvia-ui (Fenster) │   (Ed25519-Identität)      │  Signaling,Relay │
 └───────┬────────────────┘                            │  Konten, Web, DB │
         │  WebRTC (DTLS/SRTP) direkt                  └────────┬─────────┘
         │  oder Relay über den Server                          │ /ws/viewer
         │  oder direkt im LAN (TCP 21118)                      │
         └──────────────────────────────────────────► ┌─────────┴────────┐
                                                      │ Viewer: Browser  │
                                                      │ oder remvia-ui   │
                                                      └──────────────────┘
```

- Der **Server** sieht nur Signaling (SDP, ICE) bzw. beim Relay verschlüsselte Rahmen.
- **Verbindungswege:**
  1. WebRTC P2P.
  2. WebRTC über TURN, falls konfiguriert.
  3. Relay über den Signaling-WebSocket. Dorthin wird automatisch gewechselt, wenn nach 10 s keine ICE-Verbindung steht.
  4. Direkt im LAN, ohne Server.

## Komponenten

### remvia-agent
- **Capture** (`src/capture/`)
  - Linux: xdg-desktop-portal (RemoteDesktop + ScreenCast) + PipeWire, mehrere Monitore. „Alle Monitore“ setzt die Bilder zu einer Leinwand zusammen (`composite.rs`); Mauspositionen werden auf den richtigen Monitor zurückgerechnet.
  - Windows/macOS (`desktop.rs`): scap (Windows Graphics Capture bzw. ScreenCaptureKit), ein Aufnahme-Thread je Monitor, „Alle Monitore“ ebenfalls über `composite.rs`. Eingaben über `remvia-input`: `SendInput` mit Scancodes bzw. `CGEvent` mit macOS-Keycodes, Text per Unicode.
  - Android (`android.rs`): Bilder kommen von der App (MediaProjection), Eingaben gehen an ihren Bedienungshilfen-Dienst.
  - Windows-Dienst (`system.rs`): DXGI Desktop Duplication bzw. GDI aus `remvia-win`. Aufnahme- und Eingabe-Threads hängen sich bei jedem Wechsel an den Eingabe-Desktop (Default ↔ Winlogon), läuft nur im Helfer.
- **Bibliothek und Programm:** `lib.rs`/`service.rs` enthalten den Dienst (Server-Verbindung, Sitzungen, Hauptfenster, LAN), `main.rs` nur Kommandozeile und Verwaltung. Unter Android startet die App den Dienst; `android.rs` ist die Brücke (JSON-Nachrichten per Poll, Fenster und Dialoge übernimmt die App).
- **Encoding:** VP8 (libvpx), Echtzeit, Bildschirminhalte, Schlüsselbild auf Anforderung.
- **Sitzung** (`session.rs`): ein Akteur je Sitzung. Der Transport ist über `link.rs` abstrahiert (WebRTC oder Relay).
- **Zugang** (`access.rs`): dauerhaftes Kennwort, Einmal-Kennwort, Bestätigung, Sperre nach Fehlversuchen. Die Konfiguration ist zur Laufzeit änderbar; das Hauptfenster ändert sie über den Agent.
- **LAN** (`lan.rs`): optionaler Mini-Server mit dem `/ws/viewer`-Protokoll für genau dieses Gerät, Gerätesuche per UDP.
- **Windows-Dienst** (`winsvc.rs`, `helper.rs`, `remote.rs`, `ipc.rs`; Win32-Teile in `crates/remvia-win`). Bei Installation für alle Benutzer läuft der Agent als Dienst „Remvia“ (LocalSystem, Sitzung 0, Konfiguration in `%ProgramData%\Remvia`).
  - Der Dienst hält Server-Verbindung, LAN und Sitzungen und beobachtet die Konsolen-Sitzung (`remvia_win::console`).
  - Je Viewer-Sitzung startet er `remvia-agent helper` als SYSTEM in der Konsolen-Sitzung (`remvia_win::spawn`: Token mit `TokenSessionId`, private Pipe als stdin/stdout, Job-Objekt). Der Helfer betreibt die normale `VideoPipeline` plus Zwischenablage. `RemotePipeline` im Dienst hat dieselbe Schnittstelle wie die lokale Pipeline und startet den Helfer neu, wenn die Konsolen-Sitzung wechselt; der Viewer bleibt verbunden.
  - Protokoll (`ipc.rs`): Rahmen `Art | Länge | Daten`, Steuernachrichten als JSON, VP8-Bilder roh.
  - Strg+Alt+Entf: Der Helfer erkennt die Tastenfolge und meldet sie, der Dienst ruft `SendSAS` auf (Richtlinie `SoftwareSASGeneration`, setzt der Installer).
  - Fenster (`remvia-ui`) startet der Dienst mit dem Token des angemeldeten Benutzers, nie als SYSTEM. Dateizugriffe laufen per Identitätswechsel als dieser Benutzer; Einstellungen ändern darf nur ein Administrator.
  - Ein vom Benutzer gestarteter `remvia-agent.exe` startet keinen zweiten Agent, sondern bittet den Dienst über `\\.\pipe\remvia-service`, das Hauptfenster zu zeigen.

### remvia-ui
- **`home`:** Hauptfenster mit den Reitern Dieses Gerät, Verbinden, Adressbuch und Einstellungen. Spricht mit dem Agent über JSON-Zeilen auf stdin/stdout (`UiLine`) und mit dem Server per HTTP (Client-Login, Adressbuch).
- **`view`:** nativer Viewer.
  - Netzwerk und Decoder kommen aus `remvia-client` (WebRTC-Empfang, VP8-Depacketizer, libvpx-Decoder bzw. Relay); die Android-App nutzt denselben Kern.
  - Bedienung: egui-Eingaben → `InputEvent`.
  - Funktionen: Toolbar wie im Web, Dateien direkt auf die Platte.
- **`confirm`, `session`:** Dialoge auf dem Gerät.
- **`tray`:** Symbol im Infobereich, eigener Prozess neben dem Agent (Linux: `ksni`, Windows/macOS: `tray-icon` mit winit-Ereignisschleife). Meldet „Öffnen“/„Beenden“ als `UiLine::Show`/`Quit`; der Agent öffnet das Hauptfenster bei Bedarf neu.
- **`check-update`, Self-Update** (`update.rs`): fragt das neueste GitHub-Release ab und wählt das Paket zur Installationsart (Windows-Installer, `.deb`, `tar.gz`, DMG). Der Agent ruft `check-update` regelmäßig auf und schickt `UiLine::Update` an Hauptfenster und Symbol; installiert wird im Hauptfenster, danach `UiLine::Restart` (Agent startet sich mit `REMVIA_RESTARTED` neu und wartet auf die Sperre des alten Prozesses).
- **Speicher:** `~/.config/remvia/client.json` mit API-Token, zuletzt verbundenen Geräten und gemerkten Schlüsseln.

### Android-App (`android/`, `crates/remvia-android`)
- `libremvia.so` (Rust, JNI über `jni-sys`) enthält Agent und Viewer-Kern; libvpx ist statisch für Android gebaut (`scripts/build-libvpx.sh`).
- Viewer: Bilder werden in Rust dekodiert und direkt in die `Surface` einer `TextureView` geschrieben (ANativeWindow); Anmeldung inkl. gemerkter Schlüssel ebenfalls in Rust.
- Agent: `ShareService` (Vordergrunddienst, MediaProjection → ImageReader, RGBA) liefert Bilder, `InputService` (Bedienungshilfe) setzt Eingaben in Gesten, globale Aktionen und Text im fokussierten Feld um.
- Kommunikation: JSON-Nachrichten, abgeholt per blockierendem Poll mit Zeitlimit; keine Rückrufe aus Rust-Threads in die JVM.

### remvia-server
- `hub.rs`: verbundene Agents, Sitzungen, Weiterleitung (JSON und Relay-Binärrahmen mit Gegendruck).
- `db.rs`: SQLite (Benutzer, Sitzungen, Geräte, Adressbuch, Protokoll, Einstellungen).
- `settings.rs`: Rangfolge Oberfläche (DB) > `.env`/Umgebung > Standard, wirkt sofort.
- `accounts.rs`: Argon2id, TOTP (RFC 6238), Wiederherstellungscodes, Login-Bremse.
- `oidc.rs`: Authorization Code + PKCE (z. B. Authentik), Gruppen aus dem ID-Token.
- `api.rs`: REST-API, CSRF-Schutz (Origin), Sicherheits-Header, Client-Login per Gerätecode.

### remvia-core / remvia-proto
- `remvia-core`:
  - Anmelde-Krypto: PBKDF2, HMAC, Sicherheitscode.
  - Relay-Verschlüsselung: ECDH P-256, HKDF-SHA256, AES-256-GCM mit impliziten Zählern; Video-Teilung in Rahmen.
- `remvia-proto`: alle Nachrichtentypen (JSON, Feld `type`).

## Verbindungsablauf

1. Der Agent verbindet sich mit `/ws/agent` und sendet `hello`: Geräte-ID und öffentlicher Ed25519-Schlüssel.
2. Der Server antwortet mit `challenge`, der Agent mit `proof` (Signatur).
3. Der Server prüft den Schlüssel: Beim ersten Kontakt merkt er ihn sich, danach muss er übereinstimmen. Erst dann folgt `welcome`.
4. Der Viewer sendet `connect { device_id, relay_key? }`. Ohne Konto ist das nur erlaubt, wenn „Verbinden nur mit Konto“ aus ist.
5. Der Server schickt `session_request` an den Agent.
6. **WebRTC:** Der Agent erstellt ein Offer mit Video-Track und den DataChannels `input`, `control` und `files`. Viewer und Agent tauschen Answer und ICE-Kandidaten aus.
7. **Relay:** Der Agent antwortet mit `relay_accept { key }`. Danach laufen Binärrahmen `[Sitzungs-ID 36 B][AES-GCM(Art + Daten)]` über beide WebSockets.
8. Der Agent sendet `auth_challenge`, der Viewer meldet sich an (siehe unten). Erst danach starten Aufnahme und Eingaben.

## Kanäle

| Kanal / Relay-Art | Inhalt |
|---|---|
| `input` / 2 | Maus und Tastatur (`InputEvent`), nur nach Anmeldung ausgeführt |
| `control` / 1 | Anmeldung, Sitzungsinfo, Monitore, Qualität, Zwischenablage, Chat, Dateiliste |
| `files` / 3+4 | `FileMessage` als Text, Inhalt in Blöcken (16 KiB) |
| Video-Track / 5 | VP8; Relay: in Teilen ≤ 60 KiB, Flag für Schlüsselbild |
| – / 6 | Schlüsselbild anfordern |

## Anmeldung am Gerät

1. Der Agent sendet `auth_challenge` mit Nonce, Salt, Iterationen und den erlaubten Verfahren.
2. **Kennwort:** Der Viewer schickt `HMAC-SHA256(PBKDF2-SHA256(kennwort, salt, 600 000), "remvia-auth-v1|nonce|fp_agent|fp_viewer")`.
3. **Bestätigung:** Beide Seiten zeigen `SHA-256("remvia-sas-v1|fp_agent|fp_viewer")` als 6 Ziffern.

`fp_*` sind die DTLS-Fingerabdrücke aus den SDPs, beim Relay `"RELAY " + SHA-256(ECDH-Schlüssel)`. Ein Server, der sich als Man-in-the-Middle einklinkt, erzeugt auf beiden Seiten unterschiedliche Werte.

## Konten (Server)

- **Lokale Konten:** Argon2id + TOTP-Pflicht (abschaltbar) + 10 Wiederherstellungscodes. Sitzungs-Cookie mit HttpOnly, SameSite=Lax und Secure bei HTTPS.
- **OIDC:** Konten automatisch anlegen oder vorhandene per E-Mail bzw. Benutzername verknüpfen. Admin-Rolle über eine Gruppe.
- **Client-Login:** Der Client fordert einen Gerätecode an, der Benutzer bestätigt im Browser (`/link.html`), der Client erhält ein API-Token (Bearer, 90 Tage). Danach ordnet er das Gerät seinem Konto zu (`claim`).
- **Sichtbarkeit:** Ohne Konto gibt es keine Geräteliste. Benutzer sehen eigene Geräte und ihr Adressbuch, Admins alle Geräte.
