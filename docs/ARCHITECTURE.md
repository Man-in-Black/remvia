# Architektur

## Überblick

```
 ┌────────────────┐        WebSocket (Signaling)        ┌────────────────┐
 │  remvia-agent  │ ◄──────────────────────────────────► │ remvia-server  │
 │ (Win/Linux/Mac)│                                      │  Signaling,    │
 └───────┬────────┘                                      │  API, Web-UI   │
         │                                               └───────┬────────┘
         │   WebRTC (DTLS/SRTP, E2E)                             │ WebSocket
         │   Video-Track + DataChannel "input"                   │ (Signaling)
         │                                               ┌───────┴────────┐
         └──────────── direkt (P2P) oder via TURN ──────►│ Browser-Viewer │
                                                         └────────────────┘
```

- **Server** sieht nur Signaling (SDP, ICE-Kandidaten). Bild und Eingaben laufen per WebRTC direkt zwischen Agent und Viewer, Ende-zu-Ende verschlüsselt.
- Wenn kein direkter Weg möglich ist (symmetrisches NAT, strenge Firewalls), läuft der Verkehr über einen **TURN-Relay** (coturn). Auch dann bleibt er verschlüsselt.

## Komponenten

### remvia-agent (Rust)
- **Capture** (`src/capture/`), je Plattform:
  - Windows: DXGI Desktop Duplication
  - Linux: xdg-desktop-portal (ScreenCast) + PipeWire, für Wayland und X11.
    Das Restore-Token liegt in `~/.config/remvia/screencast-restore-token`;
    damit muss die Freigabe nur einmal am Gerät bestätigt werden.
  - macOS: ScreenCaptureKit
- **Encoding**: VP8 (libvpx) bzw. H.264 (openh264 / Hardware-Encoder) – später AV1.
- **Input** (`src/input/`): Windows `SendInput`, macOS `CGEvent`, Linux XTest bzw. `uinput` / RemoteDesktop-Portal.
- **Dienst**: Windows-Service mit Helper-Prozess in der Benutzersitzung, systemd-Unit unter Linux, LaunchDaemon/LaunchAgent unter macOS.

### remvia-server (Rust, axum)
- WebSocket-Endpunkte `/ws/agent` und `/ws/viewer`.
- Hält die Liste verbundener Agents und leitet Signaling-Nachrichten innerhalb einer Session weiter.
- Liefert `web/` als statische Dateien aus.
- Später: REST-API, Benutzer/Rollen, OIDC-Login, 2FA, Audit-Log, Datenbank (PostgreSQL oder SQLite).

### remvia-proto
Gemeinsame Typen, als JSON serialisiert (Feld `type` als Diskriminator). Siehe `crates/remvia-proto/src/lib.rs`.

## Verbindungsablauf

1. Agent verbindet sich mit `/ws/agent` und sendet `hello` (Geräte-ID, Hostname, OS).
2. Viewer verbindet sich mit `/ws/viewer` und sendet `connect { device_id }`.
3. Server erzeugt eine `session_id` und schickt `session_request` an den Agent.
4. Agent erstellt das WebRTC-Offer (Video-Track + DataChannel `input`) und sendet `offer`.
5. Server leitet `offer` an den Viewer weiter, der mit `answer` antwortet.
6. Beide Seiten tauschen `ice_candidate` aus, bis die Verbindung steht.
7. Viewer schickt Maus-/Tastatur-Events als `InputEvent` über den DataChannel.

## Sicherheitsprinzipien

- Server hat **keinen Zugriff** auf Bild- oder Eingabedaten (E2E über DTLS).
- Agents authentifizieren sich mit einem eigenen Schlüsselpaar (geplant: Etappe 3).
- Beaufsichtigte Sitzungen nur nach Bestätigung am Gerät, unbeaufsichtigte nur für berechtigte Benutzer.
- Jede Sitzung wird im Audit-Log festgehalten.
