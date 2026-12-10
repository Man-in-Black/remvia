# Remvia hinter einem Cloudflare-Tunnel

Mit `cloudflared` ist der Server ohne offenen Port und ohne eigenes Zertifikat
aus dem Internet erreichbar. TLS übernimmt Cloudflare.

## Variante A: Docker Compose (am einfachsten)

1. Im Cloudflare-Dashboard unter **Zero Trust → Networks → Tunnels** einen Tunnel anlegen (Typ *cloudflared*) und den Token kopieren.
2. Beim Tunnel einen **Public Hostname** hinzufügen: `remote.example.org` → Dienst `HTTP`, URL `remvia:8080`.
3. `.env`:

```bash
REMVIA_PUBLIC_URL=https://remote.example.org
REMVIA_TRUST_PROXY=true
TUNNEL_TOKEN=eyJ...
```

4. Starten:

```bash
docker compose --profile tunnel up -d
```

Der Server ist dann nur über den Tunnel erreichbar (und lokal auf `127.0.0.1:8080`). Damit ist `REMVIA_TRUST_PROXY=true` unbedenklich.

## Variante B: cloudflared auf dem Host

### 1. Server lokal starten

`.env` (siehe `.env.example`):

```bash
REMVIA_LISTEN=127.0.0.1:8080
REMVIA_PUBLIC_URL=https://remote.example.org
REMVIA_TRUST_PROXY=true
```

`REMVIA_TRUST_PROXY=true` liest die echte Client-IP aus `CF-Connecting-IP`.
Das ist wichtig für die Login-Bremse und das Protokoll. Aktivieren Sie es nur,
wenn der Server ausschließlich über den Tunnel erreichbar ist (Listen-Adresse
127.0.0.1).

### 2. Tunnel einrichten

```bash
cloudflared tunnel login
cloudflared tunnel create remvia
cloudflared tunnel route dns remvia remote.example.org
```

`~/.cloudflared/config.yml`:

```yaml
tunnel: remvia
credentials-file: /root/.cloudflared/<TUNNEL-ID>.json
ingress:
  - hostname: remote.example.org
    service: http://127.0.0.1:8080
  - service: http_status:404
```

```bash
cloudflared tunnel run remvia
```

WebSockets funktionieren ohne weitere Einstellung. Server, Agent und Viewer
senden alle 30 Sekunden einen Ping. Cloudflare trennt Verbindungen sonst nach
100 Sekunden Leerlauf.

## Agents und Clients

```bash
remvia-agent --server https://remote.example.org
```

Die Adresse lässt sich auch im Hauptfenster unter **Einstellungen → Server**
ändern. `https://` wird automatisch zu `wss://`.

## Verbindungswege

| Weg | Wann | Durch den Tunnel? |
|---|---|---|
| WebRTC direkt (P2P) | Beide Seiten können sich über STUN/NAT erreichen | Nur das Signaling |
| WebRTC über TURN | Eigener TURN-Server konfiguriert | Nein, UDP direkt zum TURN-Server |
| **Relay** | Keine Direktverbindung nach 10 s oder „Immer Relay“ | Ja, über den Signaling-WebSocket |

Cloudflare leitet nur HTTP und WebSocket weiter, kein UDP. Damit
Direktverbindungen über das Internet häufiger klappen, sollte ein STUN-Server
eingetragen sein (Verwaltung → Einstellungen → STUN/TURN), zum Beispiel:

```text
stun:stun.cloudflare.com:3478
```

Wenn trotzdem keine Direktverbindung zustande kommt, wechseln Browser und
Client automatisch auf das Relay. Das Relay ist Ende-zu-Ende verschlüsselt
(ECDH P-256 + AES-256-GCM). Cloudflare und der Remvia-Server sehen nur
verschlüsselte Rahmen. Bei vielen gleichzeitigen Sitzungen ist ein eigener
TURN-Server (coturn) auf einem Host mit offenem UDP-Port schneller.

## Cloudflare Access (optional)

Wenn Sie die Weboberfläche zusätzlich mit Cloudflare Access schützen, müssen
diese Pfade **ausgenommen** werden (Bypass), weil Agents und Clients sich
selbst authentifizieren:

- `/ws/agent` – Agents (Ed25519-Geräteschlüssel)
- `/ws/viewer` – Viewer (Geräte-Anmeldung Ende-zu-Ende, optional Konto)
- `/api/client/*` – Client-Login per Gerätecode

Die übrigen Pfade (`/`, `/login.html`, `/api/…`, `/auth/oidc/…`) dürfen hinter
Access liegen.

## OIDC mit Authentik

1. In Authentik einen **OAuth2/OpenID Provider** anlegen:
   - Client-Typ: *Confidential*
   - Redirect-URI: `https://remote.example.org/auth/oidc/callback`
   - Scopes: `openid`, `email`, `profile`. Der Claim `groups` ist bei Authentik
     im Profil enthalten.
2. Eine Anwendung mit diesem Provider anlegen. Die Issuer-URL lautet dann
   `https://auth.example.org/application/o/<slug>/`.
3. In Remvia unter **Verwaltung → Einstellungen → OIDC** eintragen (oder per
   `.env`):
   - Issuer-URL
   - Client-ID
   - Client-Secret
   - optional die Gruppen für Benutzer und Admins
