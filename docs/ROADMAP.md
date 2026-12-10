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

## Offen

### Plattformen
- [ ] Linux unter GNOME und X11 testen
- [ ] Windows: Bild testen, Steuerung (SendInput), Dienst für unbeaufsichtigten Zugriff und UAC
- [ ] macOS: ScreenCaptureKit, CGEvent, TCC-Rechte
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
