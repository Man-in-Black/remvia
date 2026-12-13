# Roadmap

## Erledigt

### Etappe 1 – Bild
- [x] Signaling-Server und Web-Viewer
- [x] Agent: VP8-Encoder, WebRTC-Track, Testbild
- [x] Linux-Bildschirmaufnahme über xdg-desktop-portal und PipeWire (getestet: KDE Plasma, Wayland), Restore-Token
- [x] Ganzzahlige Verkleinerung großer Bildschirme

### Etappe 2 – Fernsteuerung und Sitzungsfunktionen
- [x] Maus und Tastatur über RemoteDesktop-Portal
- [x] Anmeldung: Bestätigung, dauerhaftes Kennwort, Einmal-Kennwort; Sicherheitscode
- [x] Monitore umschalten inkl. „Alle Monitore“
- [x] Zwischenablage, „Zwischenablage tippen“, Sondertasten, Qualitätsstufen
- [x] Dateien hoch- und herunterladen, Dateibrowser, Chat
- [x] TLS für Server und Agent

### Etappe 3 – Client, Konten, Tunnel
- [x] Relay über den Server-WebSocket, Ende-zu-Ende verschlüsselt, automatischer Wechsel
- [x] Nativer Client: Hauptfenster mit Einstellungen, Viewer (WebRTC/Relay), Adressbuch
- [x] Direktverbindung im LAN und Gerätesuche
- [x] Server: Konten mit TOTP, OIDC, Adressbuch, Verwaltung, Protokoll
- [x] Einstellungen per `.env` und Web-Oberfläche
- [x] Geräte-Identität (Ed25519, Schlüssel beim ersten Kontakt gemerkt), Sperre nach Fehlversuchen
- [x] Betrieb hinter Cloudflare-Tunnel (Pings, Proxy-Header, Doku)
- [x] Docker-Image und Compose (optional mit Cloudflare-Tunnel), Image-Build per GitHub Actions

### Etappe 4 – Windows, macOS, Android
- [x] Windows: Steuerung (SendInput), alle Monitore, DPI-Awareness, ohne Konsolenfenster
- [x] macOS: ScreenCaptureKit, CGEvent, Prüfung der Bedienungshilfen-Freigabe, App-Bundle
- [x] Android-App: Viewer (Touch → Maus, Tastatur, Zoom) und fernwartbares Gerät (MediaProjection, Bedienungshilfe)
- [x] Desktop- und Web-Viewer schicken bei Android-Geräten Zeichen statt Tastencodes
- [x] CI-Builds für Windows, macOS (arm64, x86_64) und Android, Release bei Tags

## Offen

### Plattformen
- [ ] Linux unter GNOME und X11 testen
- [ ] Windows und macOS auf echter Hardware testen
- [x] Windows: Dienst für unbeaufsichtigten Zugriff, UAC-Dialoge, Strg+Alt+Entf (SendSAS) – auf echter Hardware zu testen
- [ ] macOS: Signatur mit Developer-ID und Notarisierung
- [ ] Android: auf echten Geräten testen, Dateiübertragung im Viewer, Ziehen mit fortlaufenden Gesten
- [ ] Agent: systemd-Unit, Installer (MSI, PKG, DEB/RPM), Code-Signing, Auto-Update

### Funktionen (Vorbild MeshCentral/RustDesk)
- [ ] Terminal/Shell über einen eigenen Kanal
- [ ] Sitzungsaufzeichnung
- [ ] Wake-on-LAN, Neustart des Geräts
- [ ] Freigabelinks für einzelne Sitzungen
- [ ] Gerätegruppen und geteilte Adressbücher, Rechte je Gruppe
- [ ] Privatsphäre-Modus bzw. Eingabesperre (unter Wayland nur eingeschränkt möglich)
- [ ] Audio
- [ ] H.264/AV1, Hardware-Encoder
- [ ] FIDO2/Passkeys als zweiter Faktor
- [ ] Viewer im Client: Datei-Dialog statt Pfadeingabe
