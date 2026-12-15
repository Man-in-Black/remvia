//! Hauptfenster des Clients: dieses Gerät (ID, Einmal-Kennwort), Verbinden,
//! Adressbuch und Einstellungen. Wird vom Agent gestartet und spricht über
//! stdin/stdout ([`remvia_proto::UiLine`]) mit ihm.

use std::{
    io::{BufRead, Write},
    process::{Command, Stdio},
    sync::{mpsc, Arc, Mutex},
    time::{Duration, Instant},
};

use eframe::egui;
use remvia_proto::{ActiveSession, UiConfig, UiLine as Line, UpdateInfo};
use serde_json::{json, Value};

use crate::{
    dialogs::{base_options, emit},
    http,
    store::{self, format_id, Store},
    theme,
    update::{self, Done},
};

#[derive(Default)]
struct FromAgent {
    otp: String,
    online: bool,
    config: Option<UiConfig>,
    result: Option<(bool, String, Instant)>,
    /// Neue Version (vom Agent gemeldet).
    update: Option<UpdateInfo>,
    /// Aktuell verbundene eingehende Fernwartungs-Sitzungen.
    sessions: Vec<ActiveSession>,
}

/// Fortschritt des Self-Updates.
#[derive(Clone, PartialEq)]
enum Updating {
    Idle,
    /// Download (0…1).
    Download(f32),
    Installing,
    /// Fertig; Remvia startet neu bzw. der Installer übernimmt.
    Restarting,
    Failed(String),
}

/// Optionen einzeln ändern, der Rest bleibt `None`.
#[derive(Default)]
struct Opt {
    confirm: Option<bool>,
    clipboard: Option<bool>,
    files: Option<bool>,
    upload_dir: Option<String>,
    lan: Option<bool>,
    close_to_tray: Option<bool>,
    start_minimized: Option<bool>,
    auto_update: Option<bool>,
    autostart: Option<bool>,
}

fn set_options(o: Opt) {
    emit(&Line::SetOptions {
        confirm: o.confirm,
        clipboard: o.clipboard,
        files: o.files,
        upload_dir: o.upload_dir,
        lan: o.lan,
        close_to_tray: o.close_to_tray,
        start_minimized: o.start_minimized,
        auto_update: o.auto_update,
        autostart: o.autostart,
    });
}

#[derive(PartialEq, Clone, Copy)]
enum Tab {
    Device,
    Connect,
    Book,
    Settings,
}

/// Ergebnisse aus Hintergrund-Threads (HTTP).
enum Bg {
    Code { user_code: String, uri: String, device_code: String },
    LoggedIn { token: String, username: String },
    Book(Value),
    Lan(Vec<(remvia_proto::DiscoveryReply, std::net::IpAddr)>),
    Updated(Result<Done, String>),
    Error(String),
}

struct Login {
    user_code: String,
    uri: String,
}

pub fn run(id: String) -> i32 {
    let state = Arc::new(Mutex::new(FromAgent::default()));
    let mut opts = base_options([580.0, 640.0], true);
    opts.viewport = opts.viewport.with_min_inner_size([440.0, 480.0]);
    let res = eframe::run_native(
        "remvia-home",
        opts,
        Box::new(move |cc| {
            theme::install(&cc.egui_ctx);
            let ctx = cc.egui_ctx.clone();
            let st = state.clone();
            std::thread::spawn(move || {
                for line in std::io::stdin().lock().lines() {
                    let Ok(line) = line else { break };
                    if let Ok(l) = serde_json::from_str::<Line>(&line) {
                        let mut s = st.lock().unwrap();
                        match l {
                            Line::Otp { password } => s.otp = password,
                            Line::Status { online } => s.online = online,
                            Line::Config(c) => s.config = Some(c),
                            Line::Result { ok, message } => s.result = Some((ok, message, Instant::now())),
                            Line::Update(info) => s.update = Some(info),
                            Line::Sessions { sessions } => s.sessions = sessions,
                            Line::Raise => {
                                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                                // Wo das System Fokuswechsel verhindert (z. B. Wayland), wenigstens
                                // in der Taskleiste melden.
                                ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(
                                    egui::UserAttentionType::Informational,
                                ));
                            }
                            _ => {}
                        }
                    }
                    ctx.request_repaint();
                }
                // Agent beendet → Fenster schließen
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            });
            emit(&Line::GetConfig);
            let (bg_tx, bg_rx) = mpsc::channel();
            let store = Store::load();
            Ok(Box::new(Home {
                id: format_id(&id),
                raw_id: id,
                state,
                tab: Tab::Device,
                connect_id: String::new(),
                connect_pw: String::new(),
                relay: store.always_relay,
                viewer_name: store.viewer_name.clone(),
                store,
                pw1: String::new(),
                pw2: String::new(),
                server: String::new(),
                upload_dir: String::new(),
                form_loaded: false,
                bg_tx,
                bg_rx,
                login: None,
                book: None,
                book_at: None,
                book_filter: String::new(),
                error: None,
                ctx: cc.egui_ctx.clone(),
                direct: String::new(),
                lan: None,
                lan_busy: false,
                copied_at: None,
                updating: Arc::new(Mutex::new(Updating::Idle)),
            }))
        }),
    );
    match res {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("Hauptfenster konnte nicht angezeigt werden: {e}");
            2
        }
    }
}

struct Home {
    id: String,
    raw_id: String,
    state: Arc<Mutex<FromAgent>>,
    tab: Tab,
    store: Store,
    connect_id: String,
    connect_pw: String,
    relay: bool,
    viewer_name: String,
    pw1: String,
    pw2: String,
    server: String,
    upload_dir: String,
    form_loaded: bool,
    bg_tx: mpsc::Sender<Bg>,
    bg_rx: mpsc::Receiver<Bg>,
    login: Option<Login>,
    book: Option<Value>,
    book_at: Option<Instant>,
    book_filter: String,
    error: Option<String>,
    ctx: egui::Context,
    direct: String,
    lan: Option<Vec<(remvia_proto::DiscoveryReply, std::net::IpAddr)>>,
    lan_busy: bool,
    copied_at: Option<Instant>,
    updating: Arc<Mutex<Updating>>,
}

impl Home {
    fn config(&self) -> Option<UiConfig> {
        self.state.lock().unwrap().config.clone()
    }

    fn api_base(&self) -> Option<String> {
        self.config().map(|c| store::http_base(&c.server))
    }

    /// Token gilt nur für den Server, an dem es ausgestellt wurde.
    fn token(&self) -> Option<String> {
        let base = self.api_base()?;
        (self.store.api_base == base).then(|| self.store.token.clone()).flatten()
    }

    fn spawn_bg(&self, f: impl FnOnce() -> Bg + Send + 'static) {
        let tx = self.bg_tx.clone();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(f());
            ctx.request_repaint();
        });
    }

    fn open_viewer(&mut self, device_id: &str, password: Option<String>, name: &str) {
        let Some(cfg) = self.config() else { return };
        self.open_viewer_at(&store::ws_base(&cfg.server), device_id, password, name);
    }

    /// `server`: Server oder – bei Direktverbindung – das Gerät selbst.
    fn open_viewer_at(&mut self, server: &str, device_id: &str, password: Option<String>, name: &str) {
        let id: String = device_id.chars().filter(char::is_ascii_digit).collect();
        if id.len() != 9 {
            self.error = Some("Die Geräte-ID hat 9 Ziffern.".into());
            return;
        }
        self.error = None;
        self.store.viewer_name = self.viewer_name.clone();
        self.store.always_relay = self.relay;
        self.store.add_recent(&id, name);
        self.store.save();
        let Ok(exe) = std::env::current_exe() else { return };
        let mut cmd = Command::new(exe);
        cmd.args(["view", "--id", &id, "--server", server]);
        if !name.is_empty() {
            cmd.args(["--title", name]);
        }
        if self.relay {
            cmd.arg("--relay");
        }
        if password.is_some() {
            cmd.arg("--password-stdin");
        }
        cmd.stdin(Stdio::piped()).stdout(Stdio::null());
        crate::store::hide_console(&mut cmd);
        match cmd.spawn() {
            Ok(mut child) => {
                if let (Some(pw), Some(mut stdin)) = (password, child.stdin.take()) {
                    let _ = writeln!(stdin, "{pw}");
                }
                // Prozess läuft eigenständig weiter; Zombie vermeiden.
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
            }
            Err(e) => self.error = Some(format!("Viewer konnte nicht gestartet werden: {e}")),
        }
    }

    fn poll_bg(&mut self) {
        while let Ok(ev) = self.bg_rx.try_recv() {
            match ev {
                Bg::Code { user_code, uri, device_code } => {
                    store::open_external(&uri);
                    self.login = Some(Login { user_code, uri });
                    let base = self.api_base().unwrap_or_default();
                    self.spawn_bg(move || poll_token(&base, &device_code));
                }
                Bg::LoggedIn { token, username } => {
                    self.login = None;
                    self.store.api_base = self.api_base().unwrap_or_default();
                    self.store.token = Some(token.clone());
                    self.store.username = Some(username);
                    self.store.save();
                    // Dieses Gerät gleich dem Konto zuordnen.
                    emit(&Line::Claim { token });
                    self.book_at = None;
                }
                Bg::Book(v) => self.book = Some(v),
                Bg::Lan(list) => {
                    self.lan_busy = false;
                    self.lan = Some(list);
                }
                Bg::Updated(res) => {
                    let next = match res {
                        Ok(Done::Restart) => {
                            // Agent startet mit den neuen Dateien neu und
                            // öffnet dabei ein neues Hauptfenster.
                            emit(&Line::Restart);
                            Updating::Restarting
                        }
                        Ok(Done::InstallerRunning) => Updating::Restarting,
                        Err(e) => Updating::Failed(e),
                    };
                    *self.updating.lock().unwrap() = next;
                }
                Bg::Error(e) => {
                    self.login = None;
                    self.error = Some(e);
                }
            }
        }
    }

    fn start_update(&mut self, info: UpdateInfo) {
        *self.updating.lock().unwrap() = Updating::Download(0.0);
        let state = self.updating.clone();
        let ctx = self.ctx.clone();
        self.spawn_bg(move || {
            let progress = |f: f32| {
                let mut s = state.lock().unwrap();
                *s = if f >= 1.0 { Updating::Installing } else { Updating::Download(f) };
                ctx.request_repaint();
            };
            Bg::Updated(update::install(&info, &progress))
        });
    }

    /// Hinweis auf eine neue Version, oben auf jeder Seite.
    fn update_banner(&mut self, ui: &mut egui::Ui) {
        let Some(info) = self.state.lock().unwrap().update.clone() else { return };
        let state = self.updating.lock().unwrap().clone();
        let p = theme::pal(ui);
        theme::card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(theme::strong(format!("Remvia {} ist verfügbar", info.version)));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    theme::pill(ui, p.accent, "Update", false);
                });
            });
            ui.label(theme::hint(ui, format!("Installiert ist Version {}.", update::VERSION)));
            ui.add_space(4.0);
            match &state {
                Updating::Download(f) => {
                    ui.add(egui::ProgressBar::new(*f).text(format!("Wird heruntergeladen … {:.0} %", f * 100.0)));
                }
                Updating::Installing => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Wird installiert …");
                    });
                }
                Updating::Restarting => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Remvia wird neu gestartet …");
                    });
                }
                Updating::Idle | Updating::Failed(_) => {
                    if let Updating::Failed(e) = &state {
                        ui.label(egui::RichText::new(e).color(p.danger));
                    }
                    ui.horizontal(|ui| {
                        if info.asset.is_some() {
                            let label = if matches!(state, Updating::Failed(_)) { "Erneut versuchen" } else { "Jetzt aktualisieren" };
                            if theme::button(ui, label, theme::Kind::Primary).clicked() {
                                self.start_update(info.clone());
                            }
                        }
                        if !info.notes_url.is_empty() && theme::button(ui, "Versionshinweise", theme::Kind::Secondary).clicked() {
                            store::open_external(&info.notes_url);
                        }
                    });
                    if info.asset.is_none() {
                        ui.label(theme::hint(ui, "Diese Installation lässt sich nicht automatisch aktualisieren – bitte das passende Paket von der Release-Seite installieren."));
                    } else if cfg!(target_os = "linux") && update::install_kind() == update::Install::Deb {
                        ui.label(theme::hint(ui, "Zum Installieren werden Administratorrechte abgefragt."));
                    }
                }
            }
        });
        ui.add_space(10.0);
    }

    fn header(&self, ui: &mut egui::Ui) {
        let (online, active_count) = {
            let s = self.state.lock().unwrap();
            (s.online, s.sessions.len())
        };
        ui.horizontal(|ui| {
            theme::logo(ui, 30.0);
            ui.label(theme::title("Remvia", 19.0));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let p = theme::pal(ui);
                if online {
                    theme::pill(ui, p.success, "Bereit", false).on_hover_text("Mit dem Server verbunden");
                } else {
                    theme::pill(ui, p.danger, "Offline", false).on_hover_text("Keine Verbindung zum Server");
                }
                if active_count > 0 {
                    let label = if active_count == 1 {
                        "1 Verbindung".to_string()
                    } else {
                        format!("{active_count} Verbindungen")
                    };
                    theme::pill(ui, p.warn, &label, false)
                        .on_hover_text("Aktive Fernwartung auf diesem Gerät – unter „Dieses Gerät“ trennbar");
                }
            });
        });
    }

    fn tab_device(&mut self, ui: &mut egui::Ui) {
        let (otp, sessions) = {
            let s = self.state.lock().unwrap();
            (s.otp.clone(), s.sessions.clone())
        };
        let p = theme::pal(ui);
        if !sessions.is_empty() {
            theme::card(ui, |ui| {
                theme::section(ui, "Aktive Verbindungen");
                for (idx, s) in sessions.iter().enumerate() {
                    if idx > 0 {
                        ui.add_space(4.0);
                        theme::divider(ui);
                        ui.add_space(4.0);
                    }
                    let short_id = &s.session_id[..8.min(s.session_id.len())];
                    ui.horizontal(|ui| {
                        theme::avatar(ui, &s.viewer_name, Some(true));
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 0.0;
                            ui.label(theme::strong(&s.viewer_name));
                            ui.label(theme::hint(ui, format!("Sitzung {short_id}")));
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if theme::small_button(ui, "Trennen", theme::Kind::Danger)
                                .on_hover_text("Diese Verbindung sofort beenden")
                                .clicked()
                            {
                                emit(&Line::DisconnectSession { session_id: s.session_id.clone() });
                            }
                        });
                    });
                }
            });
            ui.add_space(10.0);
        }
        ui.label(theme::muted(ui, "Nennen Sie diese Daten Ihrem Techniker."));
        ui.add_space(2.0);
        theme::card(ui, |ui| {
            theme::section(ui, "Ihre ID");
            ui.horizontal(|ui| {
                ui.label(theme::digits(&self.id, 30.0).color(p.text));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let copied = self.copied_at.is_some_and(|t| t.elapsed() < Duration::from_secs(2));
                    if theme::small_button(ui, if copied { "Kopiert ✔" } else { "Kopieren" }, theme::Kind::Secondary).clicked() {
                        ui.ctx().copy_text(self.raw_id.clone());
                        self.copied_at = Some(Instant::now());
                        ui.ctx().request_repaint_after(Duration::from_secs(2));
                    }
                });
            });
            ui.add_space(4.0);
            theme::divider(ui);
            ui.add_space(4.0);
            theme::section(ui, "Einmal-Kennwort");
            ui.horizontal(|ui| {
                let shown = if otp.is_empty() { "······" } else { otp.as_str() };
                ui.label(theme::digits(shown, 30.0).color(p.text));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if theme::small_button(ui, "Neu", theme::Kind::Secondary).on_hover_text("Neues Einmal-Kennwort erzeugen").clicked() {
                        emit(&Line::NewOtp);
                    }
                });
            });
            ui.label(theme::hint(ui, "Gilt für eine Sitzung und wird danach automatisch erneuert."));
        });
        if let Some(c) = self.config() {
            ui.add_space(10.0);
            theme::card(ui, |ui| {
                theme::section(ui, "So kann zugegriffen werden");
                theme::check_line(ui, true, "Mit dem Einmal-Kennwort");
                theme::check_line(ui, c.password_set, "Mit dem dauerhaften Kennwort");
                theme::check_line(ui, c.confirm, "Nach Ihrer Bestätigung am Gerät");
                if let Some(o) = &c.owner {
                    ui.add_space(2.0);
                    ui.label(theme::hint(ui, format!("Dieses Gerät gehört zum Konto „{o}“.")));
                }
            });
        }
    }

    fn tab_connect(&mut self, ui: &mut egui::Ui) {
        let mut go = false;
        theme::card(ui, |ui| {
            ui.label(theme::title("Mit einem Gerät verbinden", 16.0));
            ui.label(theme::hint(ui, "Ohne Kennwort wird am anderen Gerät eine Bestätigung angefragt."));
            ui.add_space(4.0);
            ui.label(theme::strong("Geräte-ID"));
            let r = ui.add(theme::input(&mut self.connect_id).hint_text("123 456 789").font(theme::semibold(18.0)).desired_width(f32::INFINITY));
            go |= r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            ui.label(theme::strong("Kennwort"));
            let r = ui.add(theme::input(&mut self.connect_pw).password(true).hint_text("optional").desired_width(f32::INFINITY));
            go |= r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            ui.horizontal(|ui| {
                theme::toggle(ui, &mut self.relay);
                ui.label("Immer über den Server verbinden (Relay)");
            });
            ui.add_space(2.0);
            if theme::wide_button(ui, "Verbinden", theme::Kind::Primary).clicked() || go {
                let pw = std::mem::take(&mut self.connect_pw);
                let id = self.connect_id.clone();
                self.open_viewer(&id, (!pw.is_empty()).then_some(pw), "");
            }
        });

        if !self.store.recent.is_empty() {
            ui.add_space(10.0);
            let recent = self.store.recent.clone();
            theme::card(ui, |ui| {
                theme::section(ui, "Zuletzt verbunden");
                for (i, r) in recent.iter().take(6).enumerate() {
                    if i > 0 {
                        theme::divider(ui);
                    }
                    let name = if r.name.is_empty() { "Gerät".to_string() } else { r.name.clone() };
                    if theme::device_row(ui, &name, &format_id(&r.device_id), None, true) {
                        self.open_viewer(&r.device_id, None, &r.name);
                    }
                }
            });
        }

        ui.add_space(10.0);
        theme::card(ui, |ui| {
            theme::section(ui, "Im lokalen Netz");
            ui.label(theme::hint(ui, "Ohne Server: Geräte im selben Netz, auf denen Direktverbindungen aktiviert sind."));
            ui.horizontal(|ui| {
                ui.add_enabled_ui(!self.lan_busy, |ui| {
                    if theme::small_button(ui, "Geräte suchen", theme::Kind::Secondary).clicked() {
                        self.lan_busy = true;
                        self.spawn_bg(|| Bg::Lan(discover_lan(Duration::from_millis(1500))));
                    }
                });
                if self.lan_busy {
                    ui.spinner();
                }
            });
            if let Some(list) = self.lan.clone() {
                let list: Vec<_> = list.into_iter().filter(|(r, _)| r.device_id != self.raw_id).collect();
                if list.is_empty() {
                    ui.label(theme::hint(ui, "Keine Geräte gefunden."));
                }
                for (r, ip) in list {
                    if theme::device_row(ui, &r.hostname, &format!("{} · {ip}", format_id(&r.device_id)), Some(true), true) {
                        let pw = std::mem::take(&mut self.connect_pw);
                        let server = format!("ws://{}", std::net::SocketAddr::new(ip, r.port));
                        self.open_viewer_at(&server, &r.device_id, (!pw.is_empty()).then_some(pw), &r.hostname);
                    }
                }
            }
            ui.add_space(2.0);
            theme::divider(ui);
            ui.add_space(2.0);
            ui.label(theme::strong("Direkt per Adresse"));
            ui.horizontal(|ui| {
                ui.add(theme::input(&mut self.direct).hint_text("192.168.1.20").desired_width(ui.available_width() - 140.0));
                if theme::button(ui, "Verbinden", theme::Kind::Secondary).on_hover_text("Geräte-ID oben eintragen").clicked() && !self.direct.trim().is_empty() {
                    let host = self.direct.trim();
                    let server = if host.contains("://") {
                        host.to_string()
                    } else if host.contains(':') && !host.starts_with('[') && host.matches(':').count() == 1 {
                        format!("ws://{host}")
                    } else {
                        format!("ws://{host}:{}", remvia_proto::LAN_PORT)
                    };
                    let pw = std::mem::take(&mut self.connect_pw);
                    let id = self.connect_id.clone();
                    self.open_viewer_at(&server, &id, (!pw.is_empty()).then_some(pw), "");
                }
            });
            ui.label(theme::hint(ui, "Die Geräte-ID oben muss ausgefüllt sein."));
        });
    }

    fn tab_book(&mut self, ui: &mut egui::Ui) {
        let Some(base) = self.api_base() else { return };
        let Some(token) = self.token() else {
            theme::card(ui, |ui| {
                ui.label(theme::title("Adressbuch", 16.0));
                ui.label(theme::muted(ui, "Melden Sie sich am Server an, um Ihr Adressbuch zu nutzen und dieses Gerät Ihrem Konto zuzuordnen."));
                ui.add_space(6.0);
                match &self.login {
                    Some(l) => {
                        theme::section(ui, "Code im Browser bestätigen");
                        ui.label(theme::digits(&l.user_code, 26.0));
                        if ui.link(&l.uri).clicked() {
                            store::open_external(&l.uri);
                        }
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(theme::hint(ui, "Warte auf Bestätigung …"));
                        });
                    }
                    None => {
                        if theme::wide_button(ui, "Im Browser anmelden", theme::Kind::Primary).clicked() {
                            let label = format!("Remvia-Client {}", self.id);
                            let b = base.clone();
                            self.spawn_bg(move || match http::post(&format!("{b}/api/client/code"), None, &json!({ "label": label })) {
                                Ok(v) => Bg::Code {
                                    user_code: v["user_code"].as_str().unwrap_or_default().into(),
                                    uri: v["verification_uri"].as_str().unwrap_or_default().into(),
                                    device_code: v["device_code"].as_str().unwrap_or_default().into(),
                                },
                                Err(e) => Bg::Error(e),
                            });
                        }
                    }
                }
            });
            return;
        };

        // Alle 15 s aktualisieren
        if self.book_at.is_none_or(|t| t.elapsed() > Duration::from_secs(15)) {
            self.book_at = Some(Instant::now());
            let (b, t) = (base.clone(), token.clone());
            self.spawn_bg(move || match http::get(&format!("{b}/api/book"), Some(&t)) {
                Ok(v) => Bg::Book(v),
                Err(e) => Bg::Error(e),
            });
        }
        let user = self.store.username.clone().unwrap_or_default();
        ui.horizontal(|ui| {
            theme::avatar(ui, &user, None);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                ui.label(theme::strong(&user));
                ui.label(theme::hint(ui, "Angemeldet"));
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if theme::small_button(ui, "Abmelden", theme::Kind::Ghost).clicked() {
                    let (b, t) = (base.clone(), token.clone());
                    std::thread::spawn(move || {
                        let _ = http::post(&format!("{b}/api/logout"), Some(&t), &json!({}));
                    });
                    self.store.token = None;
                    self.store.username = None;
                    self.store.save();
                    self.book = None;
                }
                if theme::small_button(ui, "Im Browser bearbeiten", theme::Kind::Secondary).clicked() {
                    store::open_external(&format!("{base}/book.html"));
                }
            });
        });
        ui.add_space(4.0);
        ui.add(theme::input(&mut self.book_filter).hint_text("Suchen nach Name, ID oder Tag …").desired_width(f32::INFINITY));
        ui.add_space(4.0);
        let Some(book) = self.book.clone() else {
            ui.spinner();
            return;
        };
        let filter = self.book_filter.to_lowercase();
        let mut rows: Vec<(String, String, bool, String)> = vec![];
        for e in book["entries"].as_array().into_iter().flatten() {
            let id = e["device_id"].as_str().unwrap_or_default().to_string();
            let name = [e["alias"].as_str(), e["hostname"].as_str()].into_iter().flatten().find(|s| !s.is_empty()).unwrap_or("Unbekannt").to_string();
            let tags = e["tags"].as_array().map(|t| t.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(", ")).unwrap_or_default();
            rows.push((id, name, e["online"].as_bool().unwrap_or(false), tags));
        }
        for o in book["owned"].as_array().into_iter().flatten() {
            let id = o["device"]["device_id"].as_str().unwrap_or_default().to_string();
            if rows.iter().any(|r| r.0 == id) || id == self.raw_id {
                continue;
            }
            rows.push((id, o["device"]["hostname"].as_str().unwrap_or_default().into(), o["online"].as_bool().unwrap_or(false), "Meine Geräte".into()));
        }
        let total = rows.len();
        rows.retain(|(id, name, _, tags)| filter.is_empty() || format!("{id} {name} {tags}").to_lowercase().contains(&filter));
        theme::card(ui, |ui| {
            if total == 0 {
                ui.label(theme::muted(ui, "Noch keine Geräte im Adressbuch."));
            } else if rows.is_empty() {
                ui.label(theme::muted(ui, "Keine Treffer."));
            }
            for (i, (id, name, online, tags)) in rows.into_iter().enumerate() {
                if i > 0 {
                    theme::divider(ui);
                }
                let meta = if tags.is_empty() { format_id(&id) } else { format!("{} · {tags}", format_id(&id)) };
                if theme::device_row(ui, &name, &meta, Some(online), online) {
                    self.open_viewer(&id, None, &name);
                }
            }
        });
    }

    fn tab_settings(&mut self, ui: &mut egui::Ui) {
        let Some(c) = self.config() else {
            ui.spinner();
            return;
        };
        if !self.form_loaded {
            // Gespeichert ist wss://…; angezeigt wie im Browser (https://…).
            self.server = store::http_base(&c.server);
            self.upload_dir = c.upload_dir.clone();
            self.form_loaded = true;
        }
        theme::card(ui, |ui| {
            theme::section(ui, "Zugriff auf dieses Gerät");
            let mut confirm = c.confirm;
            if theme::setting(ui, &mut confirm, "Bestätigung am Gerät", "Techniker können ohne Kennwort anfragen, Sie lassen den Zugriff zu.") {
                set_options(Opt { confirm: Some(confirm), ..Default::default() });
            }
            theme::divider(ui);
            let mut clip = c.clipboard;
            if theme::setting(ui, &mut clip, "Zwischenablage", "Text zwischen beiden Geräten abgleichen.") {
                set_options(Opt { clipboard: Some(clip), ..Default::default() });
            }
            theme::divider(ui);
            let mut files = c.files;
            if theme::setting(ui, &mut files, "Dateiübertragung", "Techniker dürfen Dateien senden und abrufen.") {
                set_options(Opt { files: Some(files), ..Default::default() });
            }
            theme::divider(ui);
            let mut lan = c.lan;
            if theme::setting(ui, &mut lan, "Direktverbindungen im lokalen Netz", "Andere Remvia-Clients im LAN können sich ohne Server verbinden (Anmeldung wie gewohnt).") {
                set_options(Opt { lan: Some(lan), ..Default::default() });
            }
            theme::divider(ui);
            ui.label(theme::strong("Upload-Ordner"));
            ui.horizontal(|ui| {
                ui.add(theme::input(&mut self.upload_dir).desired_width(ui.available_width() - 132.0));
                if theme::button(ui, "Übernehmen", theme::Kind::Secondary).clicked() {
                    set_options(Opt { upload_dir: Some(self.upload_dir.clone()), ..Default::default() });
                }
            });
        });

        ui.add_space(10.0);
        theme::card(ui, |ui| {
            theme::section(ui, "Programm");
            let mut tray = c.close_to_tray;
            if theme::setting(ui, &mut tray, "Beim Schließen in den Infobereich minimieren", "Das Fenster (X) schließt nur die Ansicht; Remvia bleibt für Techniker erreichbar. Öffnen und Beenden über das Symbol im Infobereich.") {
                set_options(Opt { close_to_tray: Some(tray), ..Default::default() });
            }
            theme::divider(ui);
            let mut autostart = c.autostart;
            let autostart_hint = if c.autostart_by_service {
                "Remvia läuft als Windows-Dienst und startet bereits automatisch mit dem System."
            } else {
                "Startet Remvia automatisch beim Anmelden am System."
            };
            ui.add_enabled_ui(!c.autostart_by_service, |ui| {
                if theme::setting(ui, &mut autostart, "Bei der Anmeldung automatisch starten", autostart_hint) {
                    set_options(Opt { autostart: Some(autostart), ..Default::default() });
                }
            });
            theme::divider(ui);
            let mut min = c.start_minimized;
            if theme::setting(ui, &mut min, "Minimiert starten", "Beim Start (z. B. bei der Anmeldung) nur das Symbol im Infobereich anzeigen.") {
                set_options(Opt { start_minimized: Some(min), ..Default::default() });
            }
            theme::divider(ui);
            let mut auto = c.auto_update;
            if theme::setting(ui, &mut auto, "Automatisch nach Updates suchen", "Prüft regelmäßig die Releases auf GitHub und zeigt neue Versionen hier an.") {
                set_options(Opt { auto_update: Some(auto), ..Default::default() });
            }
            theme::divider(ui);
            ui.horizontal(|ui| {
                ui.label(theme::muted(ui, format!("Version {}", update::VERSION)));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if theme::button(ui, "Beenden", theme::Kind::DangerSoft).on_hover_text("Remvia ganz beenden – danach ist dieses Gerät nicht mehr erreichbar").clicked() {
                        emit(&Line::Quit);
                    }
                    if theme::button(ui, "Nach Updates suchen", theme::Kind::Secondary).clicked() {
                        emit(&Line::CheckUpdate);
                    }
                });
            });
            if c.close_to_tray && cfg!(target_os = "linux") {
                ui.label(theme::hint(ui, "Ohne Infobereich (z. B. GNOME ohne AppIndicator-Erweiterung) läuft Remvia unsichtbar weiter – ein erneuter Start öffnet das Fenster wieder."));
            }
        });

        ui.add_space(10.0);
        theme::card(ui, |ui| {
            ui.horizontal(|ui| {
                theme::section(ui, "Dauerhaftes Kennwort");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let p = theme::pal(ui);
                    if c.password_set {
                        theme::pill(ui, p.success, "Gesetzt", false);
                    } else {
                        theme::pill(ui, p.faint, "Nicht gesetzt", false);
                    }
                });
            });
            ui.label(theme::hint(ui, "Für unbeaufsichtigten Zugriff, z. B. auf Server oder eigene Geräte."));
            ui.add(theme::input(&mut self.pw1).password(true).hint_text("Neues Kennwort (mind. 8 Zeichen)").desired_width(f32::INFINITY));
            ui.add(theme::input(&mut self.pw2).password(true).hint_text("Wiederholen").desired_width(f32::INFINITY));
            ui.horizontal(|ui| {
                if theme::button(ui, "Kennwort setzen", theme::Kind::Primary).clicked() {
                    if self.pw1 != self.pw2 {
                        self.error = Some("Die Kennwörter stimmen nicht überein.".into());
                    } else {
                        emit(&Line::SetPassword { password: Some(std::mem::take(&mut self.pw1)) });
                        self.pw2.clear();
                        self.error = None;
                    }
                }
                if c.password_set && theme::button(ui, "Entfernen", theme::Kind::DangerSoft).clicked() {
                    emit(&Line::SetPassword { password: None });
                }
            });
        });

        ui.add_space(10.0);
        theme::card(ui, |ui| {
            theme::section(ui, "Server");
            ui.horizontal(|ui| {
                ui.add(theme::input(&mut self.server).hint_text("https://remote.example.org").desired_width(ui.available_width() - 132.0));
                if theme::button(ui, "Übernehmen", theme::Kind::Secondary).clicked() {
                    emit(&Line::SetServer { url: self.server.clone() });
                }
            });
            if let Some(o) = &c.owner {
                ui.label(theme::hint(ui, format!("Zugeordnet zum Konto „{o}“.")));
            }
        });

        ui.add_space(10.0);
        theme::card(ui, |ui| {
            theme::section(ui, "Als Techniker");
            ui.label(theme::strong("Ihr Name"));
            if ui.add(theme::input(&mut self.viewer_name).hint_text("Wird am Gerät angezeigt").desired_width(f32::INFINITY)).lost_focus() {
                self.store.viewer_name = self.viewer_name.clone();
                self.store.save();
            }
            if !self.store.keys.is_empty() && theme::button(ui, &format!("Gemerkte Kennwörter löschen ({})", self.store.keys.len()), theme::Kind::DangerSoft).clicked() {
                self.store.keys.clear();
                self.store.save();
            }
        });
    }
}

/// Gerätesuche per UDP-Broadcast.
fn discover_lan(timeout: Duration) -> Vec<(remvia_proto::DiscoveryReply, std::net::IpAddr)> {
    let mut out: Vec<(remvia_proto::DiscoveryReply, std::net::IpAddr)> = vec![];
    let Ok(sock) = std::net::UdpSocket::bind("0.0.0.0:0") else { return out };
    let _ = sock.set_broadcast(true);
    let _ = sock.send_to(remvia_proto::DISCOVERY_REQUEST, ("255.255.255.255", remvia_proto::DISCOVERY_PORT));
    // Auch lokal (gleicher Rechner) antworten lassen.
    let _ = sock.send_to(remvia_proto::DISCOVERY_REQUEST, ("127.0.0.1", remvia_proto::DISCOVERY_PORT));
    let deadline = Instant::now() + timeout;
    let mut buf = [0u8; 512];
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        let _ = sock.set_read_timeout(Some(left.max(Duration::from_millis(1))));
        match sock.recv_from(&mut buf) {
            Ok((n, from)) => {
                if let Ok(r) = serde_json::from_slice::<remvia_proto::DiscoveryReply>(&buf[..n]) {
                    if !out.iter().any(|(x, _)| x.device_id == r.device_id) {
                        out.push((r, from.ip()));
                    }
                }
            }
            Err(_) => break,
        }
    }
    out
}

fn poll_token(base: &str, device_code: &str) -> Bg {
    let deadline = Instant::now() + Duration::from_secs(600);
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_secs(2));
        match http::post(&format!("{base}/api/client/token"), None, &json!({ "device_code": device_code })) {
            Ok(v) if v["status"] == "ok" => {
                return Bg::LoggedIn {
                    token: v["token"].as_str().unwrap_or_default().into(),
                    username: v["user"]["username"].as_str().unwrap_or_default().into(),
                }
            }
            Ok(_) => continue,
            Err(e) => return Bg::Error(e),
        }
    }
    Bg::Error("Anmeldung abgelaufen".into())
}

impl eframe::App for Home {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.poll_bg();
        let ctx = ui.ctx().clone();
        let p = theme::pal(ui);
        egui::Panel::top("kopf")
            .frame(egui::Frame::new().fill(p.bg).inner_margin(egui::Margin { left: 18, right: 18, top: 14, bottom: 8 }))
            .show_separator_line(false)
            .show(ui, |ui| {
                self.header(ui);
                ui.add_space(8.0);
                let mut tab = self.tab;
                let items = [(Tab::Device, "Dieses Gerät"), (Tab::Connect, "Verbinden"), (Tab::Book, "Adressbuch"), (Tab::Settings, "Einstellungen")];
                if theme::tabs(ui, &mut tab, &items) {
                    self.tab = tab;
                    if tab == Tab::Settings {
                        self.form_loaded = false;
                    }
                }
            });
        let result = self.state.lock().unwrap().result.clone();
        if let Some(e) = &self.error {
            theme::toast(&ctx, false, e);
        } else if let Some((ok, msg, at)) = &result {
            if at.elapsed() < Duration::from_secs(5) {
                theme::toast(&ctx, *ok, msg);
                ctx.request_repaint_after(Duration::from_millis(500));
            }
        }
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(p.bg).inner_margin(egui::Margin { left: 18, right: 18, top: 6, bottom: 0 }))
            .show(ui, |ui| {
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                    self.update_banner(ui);
                    match self.tab {
                        Tab::Device => self.tab_device(ui),
                        Tab::Connect => self.tab_connect(ui),
                        Tab::Book => self.tab_book(ui),
                        Tab::Settings => self.tab_settings(ui),
                    }
                    ui.add_space(18.0);
                });
            });
    }
}
