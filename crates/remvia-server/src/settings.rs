//! Laufzeit-Einstellungen des Servers.
//!
//! Rangfolge je Einstellung: **Wert aus der Web-Oberfläche (Datenbank) >
//! Umgebung bzw. `.env` > eingebauter Standard.** Änderungen in der
//! Oberfläche wirken sofort, ohne Neustart.

use std::{
    collections::HashMap,
    sync::{Arc, RwLock},
};

use anyhow::{bail, Result};
use remvia_proto::IceServer;
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Bool,
    Text,
    /// Wird nie angezeigt, nur gesetzt.
    Secret,
    Number,
    /// Eine Angabe pro Zeile.
    List,
}

pub struct Def {
    pub key: &'static str,
    pub env: &'static str,
    pub kind: Kind,
    pub default: &'static str,
    pub group: &'static str,
    pub label: &'static str,
    pub help: &'static str,
}

const fn def(
    key: &'static str,
    env: &'static str,
    kind: Kind,
    default: &'static str,
    group: &'static str,
    label: &'static str,
    help: &'static str,
) -> Def {
    Def { key, env, kind, default, group, label, help }
}

/// Alle Einstellungen, die in der Web-Oberfläche änderbar sind.
pub const DEFS: &[Def] = &[
    def("server_name", "REMVIA_SERVER_NAME", Kind::Text, "Remvia", "Allgemein", "Anzeigename", "Erscheint in der Kopfzeile und auf der Anmeldeseite."),
    def("public_url", "REMVIA_PUBLIC_URL", Kind::Text, "", "Allgemein", "Öffentliche Adresse",
        "z. B. https://remote.example.org – für OIDC-Rückleitung und Links. Leer = aus der Anfrage ableiten."),
    def("require_login", "REMVIA_REQUIRE_LOGIN", Kind::Bool, "false", "Zugriff", "Verbinden nur mit Konto",
        "Aus: Ad-hoc-Sitzungen per Geräte-ID und Kennwort/Bestätigung auch ohne Konto. An: nur angemeldete Benutzer."),
    def("local_login", "REMVIA_LOCAL_LOGIN", Kind::Bool, "true", "Zugriff", "Lokale Konten", "Anmeldung mit Benutzername und Kennwort erlauben."),
    def("require_totp", "REMVIA_REQUIRE_TOTP", Kind::Bool, "true", "Zugriff", "2FA für lokale Konten Pflicht",
        "Lokale Konten müssen einen Authenticator (TOTP) einrichten."),
    def("session_hours", "REMVIA_SESSION_HOURS", Kind::Number, "12", "Zugriff", "Sitzungsdauer (Stunden)", "Danach ist eine neue Anmeldung nötig."),
    def("login_max_attempts", "REMVIA_LOGIN_MAX_ATTEMPTS", Kind::Number, "5", "Zugriff", "Fehlversuche je IP (15 min)",
        "Weitere Anmeldeversuche dieser IP werden danach 15 Minuten lang abgelehnt."),
    def("oidc_issuer", "REMVIA_OIDC_ISSUER", Kind::Text, "", "OIDC", "Issuer-URL",
        "Authentik: https://auth.example.org/application/o/remvia/ – leer = OIDC aus."),
    def("oidc_client_id", "REMVIA_OIDC_CLIENT_ID", Kind::Text, "", "OIDC", "Client-ID", ""),
    def("oidc_client_secret", "REMVIA_OIDC_CLIENT_SECRET", Kind::Secret, "", "OIDC", "Client-Secret", "Wird nicht angezeigt."),
    def("oidc_label", "REMVIA_OIDC_LABEL", Kind::Text, "Mit Authentik anmelden", "OIDC", "Beschriftung des Knopfs", ""),
    def("oidc_auto_create", "REMVIA_OIDC_AUTO_CREATE", Kind::Bool, "true", "OIDC", "Konten automatisch anlegen",
        "Beim ersten OIDC-Login ein Konto anlegen. Aus: nur vorhandene Konten (gleiche E-Mail oder gleicher Benutzername)."),
    def("oidc_user_group", "REMVIA_OIDC_USER_GROUP", Kind::Text, "", "OIDC", "Erforderliche Gruppe",
        "Nur Mitglieder dieser Gruppe dürfen sich anmelden (Claim „groups“). Leer = alle."),
    def("oidc_admin_group", "REMVIA_OIDC_ADMIN_GROUP", Kind::Text, "", "OIDC", "Admin-Gruppe",
        "Mitglieder werden Admins (bei jedem Login abgeglichen). Leer = Admin-Rolle nur manuell."),
    def("ice_servers", "REMVIA_ICE_SERVERS", Kind::List, "", "Netzwerk", "STUN/TURN-Server",
        "Eine Angabe pro Zeile: „stun:host:3478“ oder „turn:host:3478 benutzer kennwort“. In .env mit Komma getrennt."),
    def("relay_enabled", "REMVIA_RELAY", Kind::Bool, "true", "Netzwerk", "Relay über den Server",
        "Sitzungen dürfen über den Server-WebSocket laufen, wenn keine Direktverbindung klappt (Ende-zu-Ende verschlüsselt)."),
    def("force_relay", "REMVIA_FORCE_RELAY", Kind::Bool, "false", "Netzwerk", "Immer Relay",
        "Viewer verbinden sofort über das Relay (z. B. wenn UDP generell gesperrt ist)."),
    def("trust_proxy", "REMVIA_TRUST_PROXY", Kind::Bool, "false", "Netzwerk", "Reverse-Proxy vertrauen",
        "Client-IP aus CF-Connecting-IP bzw. X-Forwarded-For lesen (Cloudflare-Tunnel, nginx). Nur aktivieren, wenn der Server nicht direkt erreichbar ist."),
    def("audit_days", "REMVIA_AUDIT_DAYS", Kind::Number, "180", "Protokoll", "Aufbewahrung (Tage)", "0 = unbegrenzt."),
];

pub fn find(key: &str) -> Option<&'static Def> {
    DEFS.iter().find(|d| d.key == key)
}

/// Prüft und normalisiert einen Wert.
pub fn validate(def: &Def, raw: &str) -> Result<String> {
    let v = raw.trim();
    Ok(match def.kind {
        Kind::Bool => match v.to_ascii_lowercase().as_str() {
            "true" | "1" | "ja" | "yes" | "on" => "true".into(),
            "false" | "0" | "nein" | "no" | "off" | "" => "false".into(),
            _ => bail!("{}: ja/nein erwartet", def.label),
        },
        Kind::Number => match v.parse::<u32>() {
            Ok(n) => n.to_string(),
            Err(_) => bail!("{}: Zahl erwartet", def.label),
        },
        Kind::List => {
            // .env: Komma-getrennt, Oberfläche: zeilenweise
            let lines: Vec<&str> = v.split(['\n', ',']).map(str::trim).filter(|l| !l.is_empty()).collect();
            for l in &lines {
                let url = l.split_whitespace().next().unwrap_or("");
                if !(url.starts_with("stun:") || url.starts_with("turn:") || url.starts_with("turns:")) {
                    bail!("{}: „{url}“ ist keine stun:/turn:-Adresse", def.label);
                }
            }
            lines.join("\n")
        }
        Kind::Text | Kind::Secret => {
            if matches!(def.key, "public_url" | "oidc_issuer") && !v.is_empty() && !(v.starts_with("https://") || v.starts_with("http://")) {
                bail!("{}: muss mit https:// beginnen", def.label);
            }
            let v = if def.key == "public_url" { v.trim_end_matches('/') } else { v };
            v.to_string()
        }
    })
}

/// Wirksame, typisierte Einstellungen.
#[derive(Debug, Clone)]
pub struct Settings {
    pub server_name: String,
    pub public_url: String,
    pub require_login: bool,
    pub local_login: bool,
    pub require_totp: bool,
    pub session_hours: u32,
    pub login_max_attempts: u32,
    pub oidc_issuer: String,
    pub oidc_client_id: String,
    pub oidc_client_secret: String,
    pub oidc_label: String,
    pub oidc_auto_create: bool,
    pub oidc_user_group: String,
    pub oidc_admin_group: String,
    pub ice_servers: Vec<IceServer>,
    pub relay_enabled: bool,
    pub force_relay: bool,
    pub trust_proxy: bool,
    pub audit_days: u32,
}

impl Settings {
    fn from_map(m: &HashMap<&'static str, String>) -> Self {
        let s = |k: &str| m.get(k).cloned().unwrap_or_default();
        let b = |k: &str| s(k) == "true";
        let n = |k: &str| s(k).parse().unwrap_or(0);
        Self {
            server_name: s("server_name"),
            public_url: s("public_url"),
            require_login: b("require_login"),
            local_login: b("local_login"),
            require_totp: b("require_totp"),
            session_hours: n("session_hours").max(1),
            login_max_attempts: n("login_max_attempts").max(1),
            oidc_issuer: s("oidc_issuer"),
            oidc_client_id: s("oidc_client_id"),
            oidc_client_secret: s("oidc_client_secret"),
            oidc_label: s("oidc_label"),
            oidc_auto_create: b("oidc_auto_create"),
            oidc_user_group: s("oidc_user_group"),
            oidc_admin_group: s("oidc_admin_group"),
            ice_servers: parse_ice(&s("ice_servers")),
            relay_enabled: b("relay_enabled"),
            force_relay: b("force_relay"),
            trust_proxy: b("trust_proxy"),
            audit_days: n("audit_days"),
        }
    }

    pub fn oidc_enabled(&self) -> bool {
        !self.oidc_issuer.is_empty() && !self.oidc_client_id.is_empty()
    }
}

fn parse_ice(list: &str) -> Vec<IceServer> {
    list.lines()
        .filter_map(|l| {
            let mut parts = l.split_whitespace();
            let url = parts.next()?.to_string();
            Some(IceServer {
                urls: vec![url],
                username: parts.next().map(str::to_string),
                credential: parts.next().map(str::to_string),
            })
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Database,
    Env,
    Default,
}

/// Für die Admin-Seite.
#[derive(Serialize)]
pub struct View {
    pub key: &'static str,
    pub env: &'static str,
    pub kind: Kind,
    pub group: &'static str,
    pub label: &'static str,
    pub help: &'static str,
    /// Bei Geheimnissen nur, ob gesetzt.
    pub value: String,
    pub is_set: bool,
    pub source: Source,
    /// Wert ohne Überschreibung in der Oberfläche (.env bzw. Standard).
    pub fallback: String,
}

pub struct Store {
    /// .env/Umgebung bzw. eingebauter Standard.
    fallback: HashMap<&'static str, (String, Source)>,
    overrides: RwLock<HashMap<&'static str, String>>,
    current: RwLock<Arc<Settings>>,
}

impl Store {
    /// `env` liefert Werte aus Umgebung/.env (in Tests austauschbar).
    pub fn new(env: impl Fn(&str) -> Option<String>, overrides: HashMap<String, String>) -> Self {
        let mut fallback = HashMap::new();
        for d in DEFS {
            let entry = match env(d.env).and_then(|v| validate(d, &v).map_err(|e| tracing::warn!("{} ignoriert: {e:#}", d.env)).ok()) {
                Some(v) => (v, Source::Env),
                None => (d.default.to_string(), Source::Default),
            };
            fallback.insert(d.key, entry);
        }
        let overrides: HashMap<&'static str, String> = overrides
            .into_iter()
            .filter_map(|(k, v)| find(&k).map(|d| (d.key, v)))
            .collect();
        let store = Self {
            fallback,
            overrides: RwLock::new(overrides),
            current: RwLock::new(Arc::new(Settings::from_map(&HashMap::new()))),
        };
        store.rebuild();
        store
    }

    fn rebuild(&self) {
        let ov = self.overrides.read().expect("Einstellungen");
        let map: HashMap<&'static str, String> = DEFS
            .iter()
            .map(|d| (d.key, ov.get(d.key).cloned().unwrap_or_else(|| self.fallback[d.key].0.clone())))
            .collect();
        *self.current.write().expect("Einstellungen") = Arc::new(Settings::from_map(&map));
    }

    pub fn get(&self) -> Arc<Settings> {
        self.current.read().expect("Einstellungen").clone()
    }

    /// Setzt eine Überschreibung (bereits validiert); Speichern übernimmt der Aufrufer.
    pub fn set(&self, key: &'static str, value: String) {
        self.overrides.write().expect("Einstellungen").insert(key, value);
        self.rebuild();
    }

    pub fn reset(&self, key: &str) {
        self.overrides.write().expect("Einstellungen").remove(key);
        self.rebuild();
    }

    pub fn views(&self) -> Vec<View> {
        let ov = self.overrides.read().expect("Einstellungen");
        DEFS.iter()
            .map(|d| {
                let (fb, fb_src) = &self.fallback[d.key];
                let (value, source) = match ov.get(d.key) {
                    Some(v) => (v.clone(), Source::Database),
                    None => (fb.clone(), *fb_src),
                };
                let secret = d.kind == Kind::Secret;
                View {
                    key: d.key,
                    env: d.env,
                    kind: d.kind,
                    group: d.group,
                    label: d.label,
                    help: d.help,
                    is_set: !value.is_empty(),
                    value: if secret { String::new() } else { value },
                    source,
                    fallback: if secret { String::new() } else { fb.clone() },
                }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn precedence_db_over_env_over_default() {
        let env = |k: &str| match k {
            "REMVIA_SERVER_NAME" => Some("Aus Env".to_string()),
            "REMVIA_REQUIRE_LOGIN" => Some("ja".to_string()),
            "REMVIA_SESSION_HOURS" => Some("kaputt".to_string()), // ungültig → Standard
            _ => None,
        };
        let store = Store::new(env, HashMap::from([("server_name".to_string(), "Aus DB".to_string())]));
        let s = store.get();
        assert_eq!(s.server_name, "Aus DB");
        assert!(s.require_login);
        assert_eq!(s.session_hours, 12);
        assert!(s.local_login);

        store.reset("server_name");
        assert_eq!(store.get().server_name, "Aus Env");
        store.set("require_login", "false".into());
        assert!(!store.get().require_login);
        let v = store.views();
        let rl = v.iter().find(|v| v.key == "require_login").unwrap();
        assert_eq!((rl.source, rl.fallback.as_str()), (Source::Database, "true"));
    }

    #[test]
    fn validation_and_ice() {
        let ice = find("ice_servers").unwrap();
        let v = validate(ice, "stun:a.example:3478, turn:b.example:3478 user pass").unwrap();
        let s = parse_ice(&v);
        assert_eq!(s.len(), 2);
        assert_eq!(s[1].username.as_deref(), Some("user"));
        assert!(validate(ice, "http://x").is_err());
        assert!(validate(find("public_url").unwrap(), "remote.example").is_err());
        assert_eq!(validate(find("public_url").unwrap(), "https://r.example/").unwrap(), "https://r.example");
        assert!(validate(find("session_hours").unwrap(), "x").is_err());
    }

    #[test]
    fn secrets_are_hidden() {
        let store = Store::new(|k| (k == "REMVIA_OIDC_CLIENT_SECRET").then(|| "s3cret".into()), HashMap::new());
        let v = store.views();
        let sec = v.iter().find(|v| v.key == "oidc_client_secret").unwrap();
        assert!(sec.is_set);
        assert!(sec.value.is_empty() && sec.fallback.is_empty());
        assert_eq!(store.get().oidc_client_secret, "s3cret");
    }
}
