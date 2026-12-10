//! Anmeldung über OpenID Connect (z. B. Authentik): Authorization Code mit
//! PKCE, Nonce und State. Gruppen kommen aus dem Claim `groups` im
//! (bereits geprüften) ID-Token.

use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

use anyhow::{anyhow, bail, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64URL, Engine};
use openidconnect::{
    core::{CoreAuthenticationFlow, CoreClient, CoreProviderMetadata},
    reqwest, AuthorizationCode, ClientId, ClientSecret, CsrfToken, IssuerUrl, Nonce, PkceCodeChallenge,
    PkceCodeVerifier, RedirectUrl, Scope, TokenResponse,
};

use crate::settings::Settings;

/// Ergebnis einer erfolgreichen OIDC-Anmeldung.
#[derive(Debug, Clone)]
pub struct Identity {
    pub subject: String,
    pub username: String,
    pub name: String,
    pub email: String,
    pub groups: Vec<String>,
}

struct Flow {
    verifier: PkceCodeVerifier,
    nonce: Nonce,
    redirect: String,
    /// Wohin nach der Anmeldung (nur lokale Pfade).
    next: String,
    created: Instant,
}

pub struct Oidc {
    http: reqwest::Client,
    flows: Mutex<HashMap<String, Flow>>,
    metadata: Mutex<Option<(String, Instant, CoreProviderMetadata)>>,
}

const FLOW_TTL: Duration = Duration::from_secs(600);
const META_TTL: Duration = Duration::from_secs(3600);

impl Oidc {
    pub fn new() -> Result<Self> {
        let http = reqwest::ClientBuilder::new()
            // Keine Weiterleitungen folgen (SSRF-Schutz).
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(15))
            .build()?;
        Ok(Self { http, flows: Mutex::new(HashMap::new()), metadata: Mutex::new(None) })
    }

    async fn provider(&self, issuer: &str) -> Result<CoreProviderMetadata> {
        if let Some((iss, t, m)) = &*self.metadata.lock().expect("OIDC") {
            if iss == issuer && t.elapsed() < META_TTL {
                return Ok(m.clone());
            }
        }
        let meta = CoreProviderMetadata::discover_async(IssuerUrl::new(issuer.to_string())?, &self.http)
            .await
            .with_context(|| format!("OIDC-Discovery bei {issuer}"))?;
        *self.metadata.lock().expect("OIDC") = Some((issuer.to_string(), Instant::now(), meta.clone()));
        Ok(meta)
    }

    /// Startet die Anmeldung; liefert die URL beim Identity-Provider.
    pub async fn start(&self, s: &Settings, redirect: String, next: String) -> Result<String> {
        let meta = self.provider(&s.oidc_issuer).await?;
        let secret = (!s.oidc_client_secret.is_empty()).then(|| ClientSecret::new(s.oidc_client_secret.clone()));
        let client = CoreClient::from_provider_metadata(meta, ClientId::new(s.oidc_client_id.clone()), secret)
            .set_redirect_uri(RedirectUrl::new(redirect.clone())?);
        let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
        let (url, state, nonce) = client
            .authorize_url(CoreAuthenticationFlow::AuthorizationCode, CsrfToken::new_random, Nonce::new_random)
            .add_scope(Scope::new("openid".into()))
            .add_scope(Scope::new("email".into()))
            .add_scope(Scope::new("profile".into()))
            .set_pkce_challenge(challenge)
            .url();
        let mut flows = self.flows.lock().expect("OIDC");
        flows.retain(|_, f| f.created.elapsed() < FLOW_TTL);
        flows.insert(state.secret().clone(), Flow { verifier, nonce, redirect, next, created: Instant::now() });
        Ok(url.to_string())
    }

    /// Rückkehr vom Identity-Provider. Liefert Identität und Ziel-Pfad.
    pub async fn finish(&self, s: &Settings, state: &str, code: &str) -> Result<(Identity, String)> {
        let flow = self
            .flows
            .lock()
            .expect("OIDC")
            .remove(state)
            .filter(|f| f.created.elapsed() < FLOW_TTL)
            .ok_or_else(|| anyhow!("Anmeldung abgelaufen oder ungültig – bitte erneut versuchen"))?;
        let meta = self.provider(&s.oidc_issuer).await?;
        let secret = (!s.oidc_client_secret.is_empty()).then(|| ClientSecret::new(s.oidc_client_secret.clone()));
        let client = CoreClient::from_provider_metadata(meta, ClientId::new(s.oidc_client_id.clone()), secret)
            .set_redirect_uri(RedirectUrl::new(flow.redirect.clone())?);
        let token = client
            .exchange_code(AuthorizationCode::new(code.to_string()))?
            .set_pkce_verifier(flow.verifier)
            .request_async(&self.http)
            .await
            .map_err(|e| anyhow!("Token-Abruf fehlgeschlagen: {e}"))?;
        let id_token = token.id_token().ok_or_else(|| anyhow!("Kein ID-Token erhalten"))?;
        let claims = id_token
            .claims(&client.id_token_verifier(), &flow.nonce)
            .map_err(|e| anyhow!("ID-Token ungültig: {e}"))?;

        let subject = claims.subject().as_str().to_string();
        let email = claims.email().map(|e| e.as_str().to_string()).unwrap_or_default();
        let username = claims
            .preferred_username()
            .map(|u| u.as_str().to_string())
            .filter(|u| !u.is_empty())
            .or_else(|| email.split('@').next().map(str::to_string).filter(|u| !u.is_empty()))
            .unwrap_or_else(|| subject.clone());
        let name = claims
            .name()
            .and_then(|n| n.get(None))
            .map(|n| n.as_str().to_string())
            .unwrap_or_default();
        // Signatur ist geprüft – zusätzliche Claims direkt aus dem Token lesen.
        let raw = serde_json::to_value(id_token)?;
        let groups = raw.as_str().map(groups_from_jwt).unwrap_or_default();

        if !s.oidc_user_group.is_empty() && !groups.iter().any(|g| g == &s.oidc_user_group) {
            bail!("Ihr Konto gehört nicht zur Gruppe „{}“", s.oidc_user_group);
        }
        Ok((Identity { subject, username, name, email, groups }, flow.next))
    }
}

fn groups_from_jwt(jwt: &str) -> Vec<String> {
    let Some(payload) = jwt.split('.').nth(1) else { return vec![] };
    let Ok(bytes) = B64URL.decode(payload.trim_end_matches('=')) else { return vec![] };
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(&bytes) else { return vec![] };
    v.get("groups")
        .and_then(|g| g.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_claim() {
        let payload = B64URL.encode(br#"{"sub":"1","groups":["remvia-admins","staff"]}"#);
        let jwt = format!("e30.{payload}.sig");
        assert_eq!(groups_from_jwt(&jwt), vec!["remvia-admins", "staff"]);
        assert!(groups_from_jwt("kaputt").is_empty());
    }
}
