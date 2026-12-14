//! REST-API für Web-Oberfläche und Client: Anmeldung (lokal + 2FA, OIDC),
//! Adressbuch, Verwaltung (Einstellungen, Benutzer, Geräte, Protokoll) und
//! Client-Login per Gerätecode.

use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    extract::{ConnectInfo, Path, Query, Request, State},
    http::{header, HeaderMap, HeaderValue, Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Redirect, Response},
    routing::{get, post, put},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tracing::{error, info, warn};

use crate::{
    accounts::{self, Limiter, Stage, Tickets},
    db::{self, Db, User},
    hub::Hub,
    oidc::Oidc,
    settings,
};

pub const COOKIE: &str = "remvia_session";

/// Angaben, die nur beim Start gesetzt werden (für die Admin-Anzeige).
#[derive(Clone, Serialize)]
pub struct Startup {
    pub listen: String,
    pub tls: bool,
    pub data_dir: String,
    pub web_dir: String,
    pub env_file: Option<String>,
}

pub struct App {
    pub hub: Hub,
    pub db: Db,
    pub settings: settings::Store,
    pub oidc: Oidc,
    pub limiter: Limiter,
    pub tickets: Tickets,
    pub codes: Mutex<HashMap<String, DeviceCode>>,
    pub setup_token: Mutex<Option<String>>,
    pub startup: Startup,
}

pub type AppState = Arc<App>;

// ------------------------------------------------------------------ Fehler

pub struct ApiError(StatusCode, String);

impl ApiError {
    pub fn bad(msg: impl Into<String>) -> Self {
        Self(StatusCode::BAD_REQUEST, msg.into())
    }
    pub fn unauthorized() -> Self {
        Self(StatusCode::UNAUTHORIZED, "Bitte anmelden".into())
    }
    pub fn forbidden() -> Self {
        Self(StatusCode::FORBIDDEN, "Keine Berechtigung".into())
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self {
        error!("API-Fehler: {e:#}");
        Self(StatusCode::INTERNAL_SERVER_ERROR, "Interner Fehler".into())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

type ApiResult<T> = Result<T, ApiError>;

// ------------------------------------------------------------------ Anfrage-Kontext

/// IP des Clients; hinter einem vertrauenswürdigen Proxy aus dessen Headern.
pub fn client_ip(app: &App, headers: &HeaderMap, peer: SocketAddr) -> IpAddr {
    if app.settings.get().trust_proxy {
        let h = |n: &str| headers.get(n).and_then(|v| v.to_str().ok());
        let forwarded = h("cf-connecting-ip")
            .or_else(|| h("x-forwarded-for").and_then(|v| v.split(',').next()))
            .or_else(|| h("x-real-ip"));
        if let Some(ip) = forwarded.and_then(|v| v.trim().parse().ok()) {
            return ip;
        }
    }
    peer.ip()
}

fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.to_string())
}

fn bearer(headers: &HeaderMap) -> Option<String> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(|t| t.trim().to_string())
}

/// Angemeldeter Benutzer (Cookie oder Bearer-Token), falls vorhanden.
pub async fn current_user(app: &App, headers: &HeaderMap) -> Option<User> {
    let token = bearer(headers).or_else(|| cookie_value(headers, COOKIE))?;
    user_for_token(app, &token).await
}

pub async fn user_for_token(app: &App, token: &str) -> Option<User> {
    let hash = accounts::token_hash(token);
    app.db.run(move |c| db::session_user(c, &hash)).await.ok().flatten().map(|(u, _)| u)
}

async fn require_user(app: &App, headers: &HeaderMap) -> ApiResult<User> {
    current_user(app, headers).await.ok_or_else(ApiError::unauthorized)
}

async fn require_admin(app: &App, headers: &HeaderMap) -> ApiResult<User> {
    let u = require_user(app, headers).await?;
    if u.is_admin { Ok(u) } else { Err(ApiError::forbidden()) }
}

/// Läuft die Seite über HTTPS (direkt, per Proxy oder laut öffentlicher URL)?
fn is_https(app: &App, headers: &HeaderMap) -> bool {
    let s = app.settings.get();
    app.startup.tls
        || s.public_url.starts_with("https://")
        || (s.trust_proxy
            && headers.get("x-forwarded-proto").and_then(|v| v.to_str().ok()) == Some("https"))
}

/// Basis-URL für Links und OIDC-Rückleitung.
pub fn base_url(app: &App, headers: &HeaderMap) -> String {
    let s = app.settings.get();
    if !s.public_url.is_empty() {
        return s.public_url.clone();
    }
    let host = headers.get(header::HOST).and_then(|v| v.to_str().ok()).unwrap_or("localhost");
    format!("{}://{host}", if is_https(app, headers) { "https" } else { "http" })
}

fn session_cookie(app: &App, headers: &HeaderMap, token: &str, hours: u32) -> HeaderValue {
    let secure = if is_https(app, headers) { "; Secure" } else { "" };
    HeaderValue::from_str(&format!(
        "{COOKIE}={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={}{secure}",
        hours as u64 * 3600
    ))
    .expect("gültiger Cookie")
}

fn clear_cookie() -> HeaderValue {
    HeaderValue::from_static("remvia_session=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0")
}

/// Neue Web-Sitzung anlegen und Cookie setzen.
async fn start_web_session(app: &App, headers: &HeaderMap, user: &User, ip: IpAddr, how: &str) -> ApiResult<Response> {
    let (token, hash) = accounts::new_token();
    let hours = app.settings.get().session_hours;
    let uid = user.id;
    let u2 = user.clone();
    let detail = how.to_string();
    let ip_s = ip.to_string();
    app.db
        .run(move |c| {
            db::create_session(c, &hash, uid, "web", "", hours)?;
            db::audit(c, Some(&u2), "login", None, &ip_s, &detail)
        })
        .await?;
    info!("Anmeldung: {} ({how}) von {ip}", user.username);
    let mut res = Json(json!({ "next": "done" })).into_response();
    res.headers_mut().insert(header::SET_COOKIE, session_cookie(app, headers, &token, hours));
    Ok(res)
}

// ------------------------------------------------------------------ Middleware

/// Prüft, ob die Anfrage eine Sitzungs-Cookie-Anmeldung (ohne Bearer-Token) trägt.
pub fn has_cookie_auth(headers: &HeaderMap) -> bool {
    bearer(headers).is_none() && cookie_value(headers, COOKIE).is_some()
}

/// Prüft, ob der `Origin`-Header zum `Host`-Header passt.
pub fn origin_matches_host(headers: &HeaderMap) -> bool {
    let host = headers.get(header::HOST).and_then(|v| v.to_str().ok()).unwrap_or("");
    let origin_host = headers
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .and_then(|o| o.split_once("://").map(|(_, h)| h));
    !host.is_empty() && origin_host == Some(host)
}

/// CSRF-Schutz: Ändernde Anfragen mit Cookie müssen vom selben Ursprung
/// kommen. Clients mit Bearer-Token senden keine Cookies.
pub async fn same_origin(req: Request, next: Next) -> Response {
    let m = req.method();
    if m != Method::GET
        && m != Method::HEAD
        && req.headers().contains_key(header::COOKIE)
        && !origin_matches_host(req.headers())
    {
        let host = req.headers().get(header::HOST).and_then(|v| v.to_str().ok()).unwrap_or("");
        let origin = req.headers().get(header::ORIGIN).and_then(|v| v.to_str().ok());
        warn!("Anfrage mit fremdem Ursprung abgelehnt ({origin:?} ≠ {host})");
        return ApiError(StatusCode::FORBIDDEN, "Ungültiger Ursprung".into()).into_response();
    }
    next.run(req).await
}

/// Sicherheits-Header für alle Antworten.
pub async fn security_headers(req: Request, next: Next) -> Response {
    let mut res = next.run(req).await;
    let h = res.headers_mut();
    h.insert("x-content-type-options", HeaderValue::from_static("nosniff"));
    h.insert("x-frame-options", HeaderValue::from_static("DENY"));
    h.insert("referrer-policy", HeaderValue::from_static("same-origin"));
    // Weboberfläche und API immer neu prüfen lassen (Dateien kommen dann per
    // If-Modified-Since als 304); sonst läuft nach einem Update im Browser
    // noch eine Weile das alte `app.js`.
    if !h.contains_key("cache-control") {
        h.insert("cache-control", HeaderValue::from_static("no-cache"));
    }
    h.insert(
        "content-security-policy",
        HeaderValue::from_static(
            "default-src 'self'; connect-src 'self' ws: wss:; img-src 'self' data: blob:; media-src 'self' blob:; \
             style-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'",
        ),
    );
    res
}

// ------------------------------------------------------------------ Router

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/info", get(info))
        .route("/api/setup", post(setup))
        .route("/api/login", post(login))
        .route("/api/login/totp", post(login_totp))
        .route("/api/logout", post(logout))
        .route("/api/totp/setup", post(totp_setup))
        .route("/api/totp/enable", post(totp_enable))
        .route("/api/me/password", post(change_password))
        .route("/api/book", get(book).post(book_add))
        .route("/api/book/{id}", put(book_update).delete(book_delete))
        .route("/api/admin/settings", get(admin_settings))
        .route("/api/admin/settings/{key}", put(admin_setting_set).delete(admin_setting_reset))
        .route("/api/admin/users", get(admin_users).post(admin_user_add))
        .route("/api/admin/users/{id}", put(admin_user_update).delete(admin_user_delete))
        .route("/api/admin/devices", get(admin_devices))
        .route("/api/admin/devices/{id}", put(admin_device_update).delete(admin_device_delete))
        .route("/api/admin/audit", get(admin_audit))
        .route("/api/client/code", post(client_code))
        .route("/api/client/code/{user_code}", get(client_code_info))
        .route("/api/client/approve", post(client_approve))
        .route("/api/client/token", post(client_token))
        .route("/auth/oidc/start", get(oidc_start))
        .route("/auth/oidc/callback", get(oidc_callback))
}

// ------------------------------------------------------------------ Info & Einrichtung

async fn info(State(app): State<AppState>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    let s = app.settings.get();
    let user = current_user(&app, &headers).await;
    let setup_needed = app.db.run(db::user_count).await? == 0;
    Ok(Json(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "server_name": s.server_name,
        "local_login": s.local_login,
        "oidc": s.oidc_enabled().then(|| s.oidc_label.clone()),
        "require_login": s.require_login,
        "relay_enabled": s.relay_enabled,
        "force_relay": s.force_relay,
        "setup_needed": setup_needed,
        "user": user,
    })))
}

#[derive(Deserialize)]
struct SetupReq {
    token: String,
    username: String,
    password: String,
}

async fn setup(State(app): State<AppState>, Json(req): Json<SetupReq>) -> ApiResult<Json<Value>> {
    let expected = app.setup_token.lock().expect("Setup").clone();
    let ok = expected.as_deref().is_some_and(|t| accounts::token_hash(t) == accounts::token_hash(req.token.trim()));
    if !ok {
        return Err(ApiError(StatusCode::FORBIDDEN, "Einrichtungs-Token ungültig (steht im Server-Log)".into()));
    }
    let username = clean_username(&req.username)?;
    accounts::check_password_policy(&req.password).map_err(|e| ApiError::bad(e.to_string()))?;
    let hash = accounts::hash_password(req.password).await?;
    let id = app
        .db
        .run(move |c| {
            if db::user_count(c)? > 0 {
                return Ok(None);
            }
            let id = db::create_user(c, &username, "", "", Some(&hash), true, None)?;
            db::audit(c, None, "setup", None, "", &format!("Erster Admin {username} angelegt"))?;
            Ok(Some(id))
        })
        .await?
        .ok_or_else(|| ApiError::bad("Der Server ist bereits eingerichtet"))?;
    *app.setup_token.lock().expect("Setup") = None;
    let ticket = app.tickets.issue(id, Stage::TotpSetup);
    Ok(Json(json!({ "next": "totp_setup", "ticket": ticket })))
}

fn clean_username(name: &str) -> ApiResult<String> {
    let n = name.trim();
    let ok = (2..=64).contains(&n.chars().count())
        && n.chars().all(|c| c.is_alphanumeric() || matches!(c, '.' | '_' | '-' | '@'));
    if ok { Ok(n.to_string()) } else { Err(ApiError::bad("Benutzername: 2–64 Zeichen, Buchstaben, Ziffern, . _ - @")) }
}

// ------------------------------------------------------------------ Login

#[derive(Deserialize)]
struct LoginReq {
    username: String,
    password: String,
}

async fn login(
    State(app): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<LoginReq>,
) -> ApiResult<Response> {
    let s = app.settings.get();
    if !s.local_login {
        return Err(ApiError::bad("Lokale Anmeldung ist deaktiviert"));
    }
    let ip = client_ip(&app, &headers, peer);
    if app.limiter.blocked(ip, s.login_max_attempts) {
        return Err(ApiError(StatusCode::TOO_MANY_REQUESTS, "Zu viele Fehlversuche – bitte später erneut versuchen".into()));
    }
    let name = req.username.trim().to_string();
    let user = app.db.run(move |c| db::user_by_name(c, &name)).await?;
    let ok = accounts::verify_password(req.password, user.as_ref().and_then(|u| u.password_hash.clone())).await;
    let user = match user {
        Some(u) if ok && !u.disabled => u,
        other => {
            app.limiter.fail(ip);
            let (uname, ip_s) = (req.username.trim().to_string(), ip.to_string());
            let reason = if other.is_some_and(|u| u.disabled) { "Konto gesperrt" } else { "falsche Zugangsdaten" };
            app.db
                .run(move |c| db::audit(c, None, "login_failed", None, &ip_s, &format!("{uname}: {reason}")))
                .await?;
            return Err(ApiError(StatusCode::UNAUTHORIZED, "Benutzername oder Kennwort falsch".into()));
        }
    };
    if user.totp_enabled {
        let ticket = app.tickets.issue(user.id, Stage::Totp);
        return Ok(Json(json!({ "next": "totp", "ticket": ticket })).into_response());
    }
    if s.require_totp {
        let ticket = app.tickets.issue(user.id, Stage::TotpSetup);
        return Ok(Json(json!({ "next": "totp_setup", "ticket": ticket })).into_response());
    }
    app.limiter.reset(ip);
    start_web_session(&app, &headers, &user, ip, "Kennwort").await
}

#[derive(Deserialize)]
struct TotpReq {
    ticket: String,
    code: String,
}

async fn login_totp(
    State(app): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<TotpReq>,
) -> ApiResult<Response> {
    let ip = client_ip(&app, &headers, peer);
    if app.limiter.blocked(ip, app.settings.get().login_max_attempts) {
        return Err(ApiError(StatusCode::TOO_MANY_REQUESTS, "Zu viele Fehlversuche – bitte später erneut versuchen".into()));
    }
    let pending = app
        .tickets
        .get(&req.ticket)
        .filter(|p| p.stage == Stage::Totp)
        .ok_or_else(|| ApiError::bad("Anmeldung abgelaufen – bitte neu beginnen"))?;
    let uid = pending.user_id;
    let code = req.code.clone();
    // TOTP oder Wiederherstellungscode prüfen (und verbrauchen).
    let result = app
        .db
        .run(move |c| {
            let Some(u) = db::user_by_id(c, uid)? else { return Ok(None) };
            if let Some(secret) = &u.totp_secret {
                if let Some(step) = accounts::verify_totp(secret, &code, db::now() as u64, u.totp_last_step) {
                    c.execute("UPDATE users SET totp_last_step = ?2 WHERE id = ?1", rusqlite::params![uid, step])?;
                    return Ok(Some((u, "Kennwort + TOTP")));
                }
            }
            let h = accounts::recovery_hash(&code);
            let used = c.execute(
                "UPDATE recovery_codes SET used = 1 WHERE user_id = ?1 AND code_hash = ?2 AND used = 0",
                rusqlite::params![uid, h],
            )?;
            Ok((used == 1).then_some((u, "Kennwort + Wiederherstellungscode")))
        })
        .await?;
    match result {
        Some((user, how)) if !user.disabled => {
            app.tickets.take(&req.ticket);
            app.limiter.reset(ip);
            start_web_session(&app, &headers, &user, ip, how).await
        }
        _ => {
            app.limiter.fail(ip);
            Err(ApiError(StatusCode::UNAUTHORIZED, "Code ungültig".into()))
        }
    }
}

async fn logout(State(app): State<AppState>, headers: HeaderMap) -> ApiResult<Response> {
    if let Some(token) = cookie_value(&headers, COOKIE).or_else(|| bearer(&headers)) {
        let hash = accounts::token_hash(&token);
        app.db.run(move |c| c.execute("DELETE FROM sessions WHERE token_hash = ?1", [hash])).await?;
    }
    let mut res = Json(json!({ "ok": true })).into_response();
    res.headers_mut().insert(header::SET_COOKIE, clear_cookie());
    Ok(res)
}

// ------------------------------------------------------------------ TOTP einrichten

#[derive(Deserialize)]
struct TotpSetupReq {
    ticket: Option<String>,
}

async fn totp_setup(State(app): State<AppState>, headers: HeaderMap, Json(req): Json<TotpSetupReq>) -> ApiResult<Json<Value>> {
    // Entweder mitten im Login (Ticket) oder als angemeldeter Benutzer.
    let ticket = match req.ticket {
        Some(t) => {
            app.tickets.get(&t).filter(|p| p.stage == Stage::TotpSetup).ok_or_else(|| ApiError::bad("Ticket abgelaufen"))?;
            t
        }
        None => {
            let u = require_user(&app, &headers).await?;
            if u.oidc && u.password_hash.is_none() {
                return Err(ApiError::bad("OIDC-Konten nutzen die 2FA des Identity-Providers"));
            }
            app.tickets.issue(u.id, Stage::TotpSetup)
        }
    };
    let pending = app.tickets.get(&ticket).ok_or_else(|| ApiError::bad("Ticket abgelaufen"))?;
    let uid = pending.user_id;
    let user = app.db.run(move |c| db::user_by_id(c, uid)).await?.ok_or_else(ApiError::unauthorized)?;
    let secret = accounts::new_totp_secret();
    app.tickets.set_secret(&ticket, secret.clone());
    let uri = accounts::otpauth_uri(&app.settings.get().server_name, &user.username, &secret);
    Ok(Json(json!({ "ticket": ticket, "secret": secret, "uri": uri, "svg": accounts::qr_svg(&uri) })))
}

async fn totp_enable(
    State(app): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<TotpReq>,
) -> ApiResult<Response> {
    let ip = client_ip(&app, &headers, peer);
    let pending = app
        .tickets
        .get(&req.ticket)
        .filter(|p| p.stage == Stage::TotpSetup)
        .ok_or_else(|| ApiError::bad("Ticket abgelaufen – bitte neu beginnen"))?;
    let secret = pending.secret.clone().ok_or_else(|| ApiError::bad("Erst den QR-Code abrufen"))?;
    let step = accounts::verify_totp(&secret, &req.code, db::now() as u64, 0)
        .ok_or_else(|| ApiError::bad("Code stimmt nicht – Uhrzeit des Telefons prüfen"))?;
    let codes = accounts::new_recovery_codes();
    let hashes: Vec<String> = codes.iter().map(|c| accounts::recovery_hash(c)).collect();
    let uid = pending.user_id;
    let ip_s = ip.to_string();
    let user = app
        .db
        .run(move |c| {
            c.execute(
                "UPDATE users SET totp_secret = ?2, totp_enabled = 1, totp_last_step = ?3 WHERE id = ?1",
                rusqlite::params![uid, secret, step],
            )?;
            c.execute("DELETE FROM recovery_codes WHERE user_id = ?1", [uid])?;
            for h in &hashes {
                c.execute("INSERT INTO recovery_codes (user_id, code_hash) VALUES (?1, ?2)", rusqlite::params![uid, h])?;
            }
            let u = db::user_by_id(c, uid)?;
            db::audit(c, u.as_ref(), "totp_enabled", None, &ip_s, "")?;
            Ok(u)
        })
        .await?
        .ok_or_else(ApiError::unauthorized)?;
    app.tickets.take(&req.ticket);

    // War das Teil des Logins? Dann jetzt anmelden.
    let logged_in = current_user(&app, &headers).await.is_some_and(|u| u.id == user.id);
    let mut res = if logged_in {
        Json(json!({ "recovery_codes": codes })).into_response()
    } else {
        let mut r = start_web_session(&app, &headers, &user, ip, "Kennwort + TOTP (eingerichtet)").await?;
        let cookie = r.headers_mut().remove(header::SET_COOKIE);
        let mut r2 = Json(json!({ "next": "done", "recovery_codes": codes })).into_response();
        if let Some(c) = cookie {
            r2.headers_mut().insert(header::SET_COOKIE, c);
        }
        r2
    };
    res.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(res)
}

#[derive(Deserialize)]
struct PasswordReq {
    current: String,
    new: String,
}

async fn change_password(State(app): State<AppState>, headers: HeaderMap, Json(req): Json<PasswordReq>) -> ApiResult<Json<Value>> {
    let user = require_user(&app, &headers).await?;
    if user.password_hash.is_none() {
        return Err(ApiError::bad("Dieses Konto meldet sich über OIDC an"));
    }
    if !accounts::verify_password(req.current, user.password_hash.clone()).await {
        return Err(ApiError::bad("Aktuelles Kennwort falsch"));
    }
    accounts::check_password_policy(&req.new).map_err(|e| ApiError::bad(e.to_string()))?;
    let hash = accounts::hash_password(req.new).await?;
    let uid = user.id;
    app.db
        .run(move |c| {
            c.execute("UPDATE users SET password_hash = ?2 WHERE id = ?1", rusqlite::params![uid, hash])?;
            db::audit(c, Some(&user), "password_changed", None, "", "")
        })
        .await?;
    Ok(Json(json!({ "ok": true })))
}

// ------------------------------------------------------------------ Adressbuch

#[derive(Serialize)]
struct BookView {
    #[serde(flatten)]
    entry: db::BookEntry,
    online: bool,
}

async fn book(State(app): State<AppState>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    let user = require_user(&app, &headers).await?;
    let uid = user.id;
    let (entries, owned) = app
        .db
        .run(move |c| {
            let entries = db::book(c, uid)?;
            let owned: Vec<db::Device> = db::list_devices(c)?.into_iter().filter(|d| d.owner_id == Some(uid)).collect();
            Ok((entries, owned))
        })
        .await?;
    let online = app.hub.online_ids();
    let entries: Vec<BookView> = entries
        .into_iter()
        .map(|e| BookView { online: online.contains(&e.device_id), entry: e })
        .collect();
    let owned: Vec<Value> = owned
        .into_iter()
        .map(|d| {
            let on = online.contains(&d.device_id);
            json!({ "device": d, "online": on })
        })
        .collect();
    Ok(Json(json!({ "entries": entries, "owned": owned })))
}

#[derive(Deserialize)]
struct BookReq {
    #[serde(default)]
    device_id: String,
    #[serde(default)]
    alias: String,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    note: String,
}

fn clean_tags(tags: &[String]) -> String {
    tags.iter()
        .map(|t| t.trim().replace(',', " "))
        .filter(|t| !t.is_empty())
        .take(20)
        .collect::<Vec<_>>()
        .join(",")
}

async fn book_add(State(app): State<AppState>, headers: HeaderMap, Json(req): Json<BookReq>) -> ApiResult<Json<Value>> {
    let user = require_user(&app, &headers).await?;
    let id: String = req.device_id.chars().filter(char::is_ascii_digit).collect();
    if !crate::hub::is_valid_device_id(&id) {
        return Err(ApiError::bad("Die Geräte-ID hat 9 Ziffern"));
    }
    let (alias, tags, note, uid) = (req.alias.trim().to_string(), clean_tags(&req.tags), req.note.trim().to_string(), user.id);
    app.db
        .run(move |c| {
            c.execute(
                "INSERT INTO address_book (user_id, device_id, alias, tags, note, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
                 ON CONFLICT (user_id, device_id) DO UPDATE SET alias = excluded.alias, tags = excluded.tags, note = excluded.note",
                rusqlite::params![uid, id, alias, tags, note, db::now()],
            )
        })
        .await?;
    Ok(Json(json!({ "ok": true })))
}

async fn book_update(
    State(app): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(req): Json<BookReq>,
) -> ApiResult<Json<Value>> {
    let user = require_user(&app, &headers).await?;
    let (alias, tags, note, uid) = (req.alias.trim().to_string(), clean_tags(&req.tags), req.note.trim().to_string(), user.id);
    let n = app
        .db
        .run(move |c| {
            c.execute(
                "UPDATE address_book SET alias = ?3, tags = ?4, note = ?5 WHERE id = ?1 AND user_id = ?2",
                rusqlite::params![id, uid, alias, tags, note],
            )
        })
        .await?;
    if n == 0 {
        return Err(ApiError(StatusCode::NOT_FOUND, "Eintrag nicht gefunden".into()));
    }
    Ok(Json(json!({ "ok": true })))
}

async fn book_delete(State(app): State<AppState>, headers: HeaderMap, Path(id): Path<i64>) -> ApiResult<Json<Value>> {
    let user = require_user(&app, &headers).await?;
    let uid = user.id;
    app.db
        .run(move |c| c.execute("DELETE FROM address_book WHERE id = ?1 AND user_id = ?2", rusqlite::params![id, uid]))
        .await?;
    Ok(Json(json!({ "ok": true })))
}

// ------------------------------------------------------------------ Verwaltung: Einstellungen

async fn admin_settings(State(app): State<AppState>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    require_admin(&app, &headers).await?;
    Ok(Json(json!({
        "settings": app.settings.views(),
        "startup": app.startup,
        "redirect_uri": format!("{}/auth/oidc/callback", base_url(&app, &headers)),
    })))
}

#[derive(Deserialize)]
struct SettingReq {
    value: Value,
}

async fn admin_setting_set(
    State(app): State<AppState>,
    headers: HeaderMap,
    Path(key): Path<String>,
    Json(req): Json<SettingReq>,
) -> ApiResult<Json<Value>> {
    let admin = require_admin(&app, &headers).await?;
    let def = settings::find(&key).ok_or_else(|| ApiError::bad("Unbekannte Einstellung"))?;
    let raw = match req.value {
        Value::String(s) => s,
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        _ => return Err(ApiError::bad("Ungültiger Wert")),
    };
    let value = settings::validate(def, &raw).map_err(|e| ApiError::bad(e.to_string()))?;
    let (k, v) = (def.key, value.clone());
    let shown = if def.kind == settings::Kind::Secret { "(geheim)".to_string() } else { value.clone() };
    app.db
        .run(move |c| {
            c.execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2) ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                rusqlite::params![k, v],
            )?;
            db::audit(c, Some(&admin), "setting_changed", None, "", &format!("{k} = {shown}"))
        })
        .await?;
    app.settings.set(def.key, value);
    Ok(Json(json!({ "ok": true })))
}

async fn admin_setting_reset(State(app): State<AppState>, headers: HeaderMap, Path(key): Path<String>) -> ApiResult<Json<Value>> {
    let admin = require_admin(&app, &headers).await?;
    let def = settings::find(&key).ok_or_else(|| ApiError::bad("Unbekannte Einstellung"))?;
    let k = def.key;
    app.db
        .run(move |c| {
            c.execute("DELETE FROM settings WHERE key = ?1", [k])?;
            db::audit(c, Some(&admin), "setting_reset", None, "", k)
        })
        .await?;
    app.settings.reset(k);
    Ok(Json(json!({ "ok": true })))
}

// ------------------------------------------------------------------ Verwaltung: Benutzer

async fn admin_users(State(app): State<AppState>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    require_admin(&app, &headers).await?;
    let users = app.db.run(db::list_users).await?;
    Ok(Json(json!({ "users": users })))
}

#[derive(Deserialize)]
struct UserReq {
    username: Option<String>,
    display_name: Option<String>,
    email: Option<String>,
    password: Option<String>,
    is_admin: Option<bool>,
    disabled: Option<bool>,
    #[serde(default)]
    reset_totp: bool,
}

async fn admin_user_add(State(app): State<AppState>, headers: HeaderMap, Json(req): Json<UserReq>) -> ApiResult<Json<Value>> {
    let admin = require_admin(&app, &headers).await?;
    let username = clean_username(req.username.as_deref().unwrap_or(""))?;
    let pw = req.password.unwrap_or_default();
    accounts::check_password_policy(&pw).map_err(|e| ApiError::bad(e.to_string()))?;
    let hash = accounts::hash_password(pw).await?;
    let (dn, email, is_admin) = (req.display_name.unwrap_or_default(), req.email.unwrap_or_default(), req.is_admin.unwrap_or(false));
    let id = app
        .db
        .run(move |c| {
            if db::user_by_name(c, &username)?.is_some() {
                return Ok(None);
            }
            let id = db::create_user(c, &username, dn.trim(), email.trim(), Some(&hash), is_admin, None)?;
            db::audit(c, Some(&admin), "user_created", None, "", &username)?;
            Ok(Some(id))
        })
        .await?
        .ok_or_else(|| ApiError::bad("Benutzername ist vergeben"))?;
    Ok(Json(json!({ "id": id })))
}

async fn admin_user_update(
    State(app): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Json(req): Json<UserReq>,
) -> ApiResult<Json<Value>> {
    let admin = require_admin(&app, &headers).await?;
    if id == admin.id && (req.is_admin == Some(false) || req.disabled == Some(true)) {
        return Err(ApiError::bad("Eigene Admin-Rechte bzw. eigenes Konto lassen sich nicht entziehen"));
    }
    let hash = match req.password {
        Some(pw) if !pw.is_empty() => {
            accounts::check_password_policy(&pw).map_err(|e| ApiError::bad(e.to_string()))?;
            Some(accounts::hash_password(pw).await?)
        }
        _ => None,
    };
    app.db
        .run(move |c| {
            let Some(u) = db::user_by_id(c, id)? else { return Ok(()) };
            let mut changes = vec![];
            if let Some(v) = req.is_admin {
                c.execute("UPDATE users SET is_admin = ?2 WHERE id = ?1", rusqlite::params![id, v])?;
                changes.push(format!("admin={v}"));
            }
            if let Some(v) = req.disabled {
                c.execute("UPDATE users SET disabled = ?2 WHERE id = ?1", rusqlite::params![id, v])?;
                if v {
                    c.execute("DELETE FROM sessions WHERE user_id = ?1", [id])?;
                }
                changes.push(format!("gesperrt={v}"));
            }
            if let Some(v) = &req.display_name {
                c.execute("UPDATE users SET display_name = ?2 WHERE id = ?1", rusqlite::params![id, v.trim()])?;
            }
            if let Some(v) = &req.email {
                c.execute("UPDATE users SET email = ?2 WHERE id = ?1", rusqlite::params![id, v.trim()])?;
            }
            if let Some(h) = &hash {
                c.execute("UPDATE users SET password_hash = ?2 WHERE id = ?1", rusqlite::params![id, h])?;
                changes.push("Kennwort neu".into());
            }
            if req.reset_totp {
                c.execute("UPDATE users SET totp_secret = NULL, totp_enabled = 0, totp_last_step = 0 WHERE id = ?1", [id])?;
                c.execute("DELETE FROM recovery_codes WHERE user_id = ?1", [id])?;
                changes.push("2FA zurückgesetzt".into());
            }
            db::audit(c, Some(&admin), "user_changed", None, "", &format!("{}: {}", u.username, changes.join(", ")))
        })
        .await?;
    Ok(Json(json!({ "ok": true })))
}

async fn admin_user_delete(State(app): State<AppState>, headers: HeaderMap, Path(id): Path<i64>) -> ApiResult<Json<Value>> {
    let admin = require_admin(&app, &headers).await?;
    if id == admin.id {
        return Err(ApiError::bad("Das eigene Konto kann nicht gelöscht werden"));
    }
    app.db
        .run(move |c| {
            if let Some(u) = db::user_by_id(c, id)? {
                c.execute("DELETE FROM users WHERE id = ?1", [id])?;
                db::audit(c, Some(&admin), "user_deleted", None, "", &u.username)?;
            }
            Ok(())
        })
        .await?;
    Ok(Json(json!({ "ok": true })))
}

// ------------------------------------------------------------------ Verwaltung: Geräte & Protokoll

async fn admin_devices(State(app): State<AppState>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    require_admin(&app, &headers).await?;
    let devices = app.db.run(db::list_devices).await?;
    let online = app.hub.online_ids();
    let list: Vec<Value> = devices
        .into_iter()
        .map(|d| {
            let on = online.contains(&d.device_id);
            json!({ "device": d, "online": on })
        })
        .collect();
    Ok(Json(json!({ "devices": list })))
}

#[derive(Deserialize)]
struct DeviceReq {
    /// Benutzername des Besitzers; leer = keiner.
    owner: Option<String>,
}

async fn admin_device_update(
    State(app): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<DeviceReq>,
) -> ApiResult<Json<Value>> {
    let admin = require_admin(&app, &headers).await?;
    let owner = req.owner.unwrap_or_default();
    let ok = app
        .db
        .run(move |c| {
            let uid = if owner.trim().is_empty() {
                None
            } else {
                match db::user_by_name(c, owner.trim())? {
                    Some(u) => Some(u.id),
                    None => return Ok(false),
                }
            };
            c.execute("UPDATE devices SET owner_id = ?2 WHERE device_id = ?1", rusqlite::params![id, uid])?;
            db::audit(c, Some(&admin), "device_owner", Some(&id), "", owner.trim())?;
            Ok(true)
        })
        .await?;
    if ok { Ok(Json(json!({ "ok": true }))) } else { Err(ApiError::bad("Benutzer nicht gefunden")) }
}

/// Gerät vergessen: Der nächste Agent mit dieser ID wird neu angelernt.
async fn admin_device_delete(State(app): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    let admin = require_admin(&app, &headers).await?;
    let id2 = id.clone();
    app.db
        .run(move |c| {
            c.execute("DELETE FROM devices WHERE device_id = ?1", [&id2])?;
            db::audit(c, Some(&admin), "device_forgotten", Some(&id2), "", "Geräteschlüssel zurückgesetzt")
        })
        .await?;
    app.hub.disconnect_agent(&id);
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct AuditQuery {
    limit: Option<u32>,
}

async fn admin_audit(State(app): State<AppState>, headers: HeaderMap, Query(q): Query<AuditQuery>) -> ApiResult<Json<Value>> {
    require_admin(&app, &headers).await?;
    let limit = q.limit.unwrap_or(200).min(2000);
    let days = app.settings.get().audit_days;
    let list = app.db.run(move |c| db::audit_list(c, limit, days)).await?;
    Ok(Json(json!({ "entries": list })))
}

// ------------------------------------------------------------------ Client-Login (Gerätecode)

pub struct DeviceCode {
    user_code: String,
    label: String,
    approved: Option<i64>,
    created: Instant,
}

const CODE_TTL: Duration = Duration::from_secs(600);

#[derive(Deserialize)]
struct CodeReq {
    #[serde(default)]
    label: String,
}

async fn client_code(State(app): State<AppState>, headers: HeaderMap, Json(req): Json<CodeReq>) -> ApiResult<Json<Value>> {
    let (device_code, _) = accounts::new_token();
    const ALPHA: &[u8] = b"BCDFGHJKLMNPQRSTVWXZ";
    let r = accounts::random_bytes::<8>();
    let uc: String = r.iter().map(|b| ALPHA[*b as usize % ALPHA.len()] as char).collect();
    let user_code = format!("{}-{}", &uc[..4], &uc[4..]);
    let label: String = req.label.chars().filter(|c| !c.is_control()).take(80).collect();
    let mut codes = app.codes.lock().expect("Codes");
    codes.retain(|_, c| c.created.elapsed() < CODE_TTL);
    if codes.len() > 1000 {
        return Err(ApiError(StatusCode::TOO_MANY_REQUESTS, "Zu viele offene Anfragen".into()));
    }
    codes.insert(device_code.clone(), DeviceCode { user_code: user_code.clone(), label, approved: None, created: Instant::now() });
    let base = base_url(&app, &headers);
    Ok(Json(json!({
        "device_code": device_code,
        "user_code": user_code,
        "verification_uri": format!("{base}/link.html?code={user_code}"),
        "expires_in": CODE_TTL.as_secs(),
        "interval": 2,
    })))
}

async fn client_code_info(State(app): State<AppState>, headers: HeaderMap, Path(user_code): Path<String>) -> ApiResult<Json<Value>> {
    require_user(&app, &headers).await?;
    let codes = app.codes.lock().expect("Codes");
    let c = codes
        .values()
        .find(|c| c.user_code.eq_ignore_ascii_case(user_code.trim()) && c.created.elapsed() < CODE_TTL)
        .ok_or_else(|| ApiError::bad("Code unbekannt oder abgelaufen"))?;
    Ok(Json(json!({ "label": c.label })))
}

#[derive(Deserialize)]
struct ApproveReq {
    user_code: String,
}

async fn client_approve(State(app): State<AppState>, headers: HeaderMap, Json(req): Json<ApproveReq>) -> ApiResult<Json<Value>> {
    let user = require_user(&app, &headers).await?;
    let label = {
        let mut codes = app.codes.lock().expect("Codes");
        let c = codes
            .values_mut()
            .find(|c| c.user_code.eq_ignore_ascii_case(req.user_code.trim()) && c.created.elapsed() < CODE_TTL && c.approved.is_none())
            .ok_or_else(|| ApiError::bad("Code unbekannt oder abgelaufen"))?;
        c.approved = Some(user.id);
        c.label.clone()
    };
    app.db.run(move |c| db::audit(c, Some(&user), "client_linked", None, "", &label)).await?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct TokenReq {
    device_code: String,
}

async fn client_token(State(app): State<AppState>, Json(req): Json<TokenReq>) -> ApiResult<Json<Value>> {
    let (uid, label) = {
        let mut codes = app.codes.lock().expect("Codes");
        match codes.get(&req.device_code) {
            None => return Err(ApiError::bad("Code unbekannt oder abgelaufen")),
            Some(c) if c.created.elapsed() >= CODE_TTL => return Err(ApiError::bad("Code abgelaufen")),
            Some(c) if c.approved.is_none() => return Ok(Json(json!({ "status": "pending" }))),
            Some(_) => {}
        }
        let c = codes.remove(&req.device_code).expect("vorhanden");
        (c.approved.expect("bestätigt"), c.label)
    };
    let (token, hash) = accounts::new_token();
    let user = app
        .db
        .run(move |c| {
            // API-Token des Clients: 90 Tage
            db::create_session(c, &hash, uid, "api", &label, 90 * 24)?;
            db::user_by_id(c, uid)
        })
        .await?;
    Ok(Json(json!({ "status": "ok", "token": token, "user": user })))
}

// ------------------------------------------------------------------ OIDC

#[derive(Deserialize)]
struct OidcStartQuery {
    next: Option<String>,
}

fn safe_next(next: Option<String>) -> String {
    match next {
        // Nur lokale Pfade, keine offenen Weiterleitungen.
        Some(n) if n.starts_with('/') && !n.starts_with("//") && !n.contains('\\') => n,
        _ => "/book.html".into(),
    }
}

async fn oidc_start(State(app): State<AppState>, headers: HeaderMap, Query(q): Query<OidcStartQuery>) -> Response {
    let s = app.settings.get();
    if !s.oidc_enabled() {
        return Redirect::to("/login.html?error=OIDC+ist+nicht+eingerichtet").into_response();
    }
    let redirect = format!("{}/auth/oidc/callback", base_url(&app, &headers));
    match app.oidc.start(&s, redirect, safe_next(q.next)).await {
        Ok(url) => Redirect::to(&url).into_response(),
        Err(e) => {
            error!("OIDC-Start: {e:#}");
            login_error("Der Identity-Provider ist nicht erreichbar")
        }
    }
}

fn login_error(msg: &str) -> Response {
    let enc: String = msg
        .bytes()
        .map(|b| if b.is_ascii_alphanumeric() { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect();
    Redirect::to(&format!("/login.html?error={enc}")).into_response()
}

#[derive(Deserialize)]
struct OidcCallback {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

async fn oidc_callback(
    State(app): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<OidcCallback>,
) -> Response {
    if let Some(e) = q.error {
        return login_error(&format!("Anmeldung abgebrochen: {}", q.error_description.unwrap_or(e)));
    }
    let (Some(code), Some(state)) = (q.code, q.state) else { return login_error("Unvollständige Antwort") };
    let s = app.settings.get();
    let ip = client_ip(&app, &headers, peer);
    let (id, next) = match app.oidc.finish(&s, &state, &code).await {
        Ok(x) => x,
        Err(e) => {
            warn!("OIDC-Anmeldung fehlgeschlagen: {e:#}");
            let ip_s = ip.to_string();
            let msg = format!("{e:#}");
            let _ = app.db.run(move |c| db::audit(c, None, "login_failed", None, &ip_s, &format!("OIDC: {msg}"))).await;
            return login_error(&format!("{e}"));
        }
    };
    let is_admin = (!s.oidc_admin_group.is_empty()).then(|| id.groups.iter().any(|g| g == &s.oidc_admin_group));
    let auto_create = s.oidc_auto_create;
    let id2 = id.clone();
    let user = app
        .db
        .run(move |c| {
            let existing = match db::user_by_oidc(c, &id2.subject)? {
                Some(u) => Some(u),
                // Vorhandenes Konto verknüpfen (gleiche E-Mail oder gleicher Name, noch ohne OIDC).
                None => {
                    let cand = match db::user_by_email(c, &id2.email)? {
                        Some(u) => Some(u),
                        None => db::user_by_name(c, &id2.username)?,
                    };
                    match cand.filter(|u| !u.oidc) {
                        Some(u) => {
                            c.execute("UPDATE users SET oidc_sub = ?2 WHERE id = ?1", rusqlite::params![u.id, id2.subject])?;
                            Some(u)
                        }
                        None => None,
                    }
                }
            };
            let uid = match existing {
                Some(u) => u.id,
                None if auto_create => {
                    let mut name = id2.username.clone();
                    let mut n = 1;
                    while db::user_by_name(c, &name)?.is_some() {
                        n += 1;
                        name = format!("{}{n}", id2.username);
                    }
                    db::create_user(c, &name, &id2.name, &id2.email, None, is_admin.unwrap_or(false), Some(&id2.subject))?
                }
                None => return Ok(None),
            };
            c.execute(
                "UPDATE users SET display_name = CASE WHEN ?2 = '' THEN display_name ELSE ?2 END, \
                 email = CASE WHEN ?3 = '' THEN email ELSE ?3 END WHERE id = ?1",
                rusqlite::params![uid, id2.name, id2.email],
            )?;
            if let Some(a) = is_admin {
                c.execute("UPDATE users SET is_admin = ?2 WHERE id = ?1", rusqlite::params![uid, a])?;
            }
            db::user_by_id(c, uid)
        })
        .await;
    let user = match user {
        Ok(Some(u)) if !u.disabled => u,
        Ok(Some(_)) => return login_error("Ihr Konto ist gesperrt"),
        Ok(None) => return login_error("Für Ihr Konto ist kein Zugang eingerichtet – bitte an den Administrator wenden"),
        Err(e) => {
            error!("OIDC-Konto: {e:#}");
            return login_error("Interner Fehler");
        }
    };
    match start_web_session(&app, &headers, &user, ip, "OIDC").await {
        Ok(mut res) => {
            let cookie = res.headers_mut().remove(header::SET_COOKIE);
            let mut r = Redirect::to(&next).into_response();
            if let Some(c) = cookie {
                r.headers_mut().insert(header::SET_COOKIE, c);
            }
            r
        }
        Err(e) => e.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_is_local_only() {
        assert_eq!(safe_next(Some("/admin.html".into())), "/admin.html");
        assert_eq!(safe_next(Some("//evil.example".into())), "/book.html");
        assert_eq!(safe_next(Some("https://evil.example".into())), "/book.html");
        assert_eq!(safe_next(Some("/\\evil".into())), "/book.html");
        assert_eq!(safe_next(None), "/book.html");
    }

    #[test]
    fn cookie_parsing() {
        let mut h = HeaderMap::new();
        h.insert(header::COOKIE, HeaderValue::from_static("a=1; remvia_session=abc; b=2"));
        assert_eq!(cookie_value(&h, COOKIE).as_deref(), Some("abc"));
        assert_eq!(cookie_value(&h, "x"), None);
        assert!(has_cookie_auth(&h));
        h.insert(header::AUTHORIZATION, HeaderValue::from_static("Bearer tok"));
        assert!(!has_cookie_auth(&h));
    }

    #[test]
    fn origin_check() {
        let mut h = HeaderMap::new();
        h.insert(header::HOST, HeaderValue::from_static("remote.example.org"));
        assert!(!origin_matches_host(&h));
        h.insert(header::ORIGIN, HeaderValue::from_static("https://remote.example.org"));
        assert!(origin_matches_host(&h));
        h.insert(header::ORIGIN, HeaderValue::from_static("https://evil.example.org"));
        assert!(!origin_matches_host(&h));
    }
}
