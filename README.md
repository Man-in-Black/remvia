# Remvia

Selbst gehostete Fernwartung für Windows, Linux und macOS.

> Status: **Etappe 1 – Prototyp** (Bildschirm eines Agents im Browser ansehen). Noch nicht produktiv einsetzbar.

## Bestandteile

| Verzeichnis | Inhalt |
|---|---|
| `crates/remvia-agent` | Agent, der auf dem ferngewarteten Rechner läuft (Bildschirmaufnahme, Encoding, Eingaben) |
| `crates/remvia-server` | Signaling-Server: vermittelt Verbindungen, liefert die Web-Konsole aus |
| `crates/remvia-proto` | Gemeinsame Nachrichtentypen (Signaling + Eingabe-Events) |
| `web/` | Web-Viewer / Konsole (reines HTML/JS, kein Build-Schritt) |
| `docs/` | Architektur und Roadmap |

Details: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) · Plan: [docs/ROADMAP.md](docs/ROADMAP.md)

## Voraussetzungen

- Rust (stable, via [rustup](https://rustup.rs))
- Für einen TURN-Relay später: [coturn](https://github.com/coturn/coturn)

## Bauen

```bash
cargo build --workspace
```

## Starten (Entwicklung)

```bash
cargo run -p remvia-server
```

```bash
cargo run -p remvia-agent -- --server ws://localhost:8080 --test-pattern
```

Danach im Browser `http://localhost:8080` öffnen und das Gerät verbinden. Ohne `--test-pattern` überträgt der Agent den Bildschirm.

Unter Linux fragt der Desktop beim ersten Mal, welcher Bildschirm geteilt werden darf. Die Freigabe wird gespeichert, spätere Sitzungen starten ohne Dialog. Zum Zurücksetzen `~/.config/remvia/screencast-restore-token` löschen.

Große Bildschirme werden standardmäßig ganzzahlig auf höchstens 1920 px Breite verkleinert (4K → 1080p). Originalauflösung mit `--max-width 0`.

Der Server lauscht standardmäßig nur auf `127.0.0.1`, weil es noch keine Anmeldung gibt.

### Systempakete (Linux, Debian/Ubuntu)

```bash
sudo apt install libvpx-dev libclang-dev clang libpipewire-0.3-dev
```
