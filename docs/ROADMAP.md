# Roadmap

## Etappe 1 – Prototyp „Sehen“
- [x] Repo-Struktur, Architektur, Protokoll-Entwurf
- [x] Signaling-Server (axum, WebSocket) + Web-Viewer
- [x] Agent: VP8-Encoder (libvpx), WebRTC-Track, Eingabekanal, Testbild
- [x] Bild eines Agents im Browser sehen (Testbild, 1280×720 @ 30 fps)
- [x] Linux-Bildschirmaufnahme über xdg-desktop-portal + PipeWire (getestet: KDE Plasma, Wayland)
- [x] Restore-Token: Freigabe nur einmal bestätigen, danach ohne Dialog
- [x] Ganzzahlige Verkleinerung großer Bildschirme (Standard: max. 1920 px Breite)
- [ ] Linux-Bildschirmaufnahme unter GNOME und unter X11 testen
- [ ] Windows-Agent: Bildschirmaufnahme testen (scap nutzt Windows Graphics Capture)

## Etappe 2 – Fernsteuerung
- [ ] Maus und Tastatur über DataChannel
- [ ] Zwischenablage
- [ ] Mehrere Monitore
- [ ] Windows-Dienst (unbeaufsichtigter Zugriff, UAC/Anmeldebildschirm)
- [ ] systemd-Unit (Linux)

## Etappe 3 – Ausbau
- [ ] macOS-Agent (ScreenCaptureKit, CGEvent, TCC-Rechte)
- [ ] TURN-Relay (coturn) und STUN
- [ ] Web-Konsole: Geräteliste, Gruppen
- [ ] Benutzer, OIDC/SSO, 2FA
- [ ] Agent-Authentifizierung per Schlüsselpaar
- [ ] Audit-Log

## Etappe 4 – Produktreife
- [ ] Dateiübertragung
- [ ] Installer: MSI, PKG, DEB/RPM
- [ ] Code-Signing und Notarisierung
- [ ] Auto-Update
- [ ] Branding / Mandantenfähigkeit
