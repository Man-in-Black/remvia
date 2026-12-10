//! Hauptfenster des Clients: dieses Gerät (ID, Einmal-Kennwort), Verbinden,
//! Adressbuch und Einstellungen. Wird vom Agent gestartet und spricht über
//! stdin/stdout ([`remvia_proto::UiLine`]) mit ihm.

use std::{
    io::{BufRead, Write},
    process::{Command, Stdio},
    sync::{mpsc, Arc, Mutex},
    time::{Duration, Instant},
};

use eframe::egui::{self, Color32, RichText};
use remvia_proto::{UiConfig, UiLine as Line};
use serde_json::{json, Value};

use crate::{
    dialogs::{base_options, emit},
    http,
    store::{self, format_id, Store},
};

#[derive(Default)]
struct FromAgent {
    otp: String,
    online: bool,
    config: Option<UiConfig>,
    result: Option<(bool, String, Instant)>,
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
    Error(String),
}

struct Login {
    user_code: String,
    uri: String,
}

pub fn run(id: String) -> i32 {
    let state = Arc::new(Mutex::new(FromAgent::default()));
    let opts = base_options([560.0, 520.0], true);
    let res = eframe::run_native(
        "remvia-home",
        opts,
        Box::new(move |cc| {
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
                Bg::Error(e) => {
                    self.login = None;
                    self.error = Some(e);
                }
            }
        }
    }

    fn header(&self, ui: &mut egui::Ui) {
        let online = self.state.lock().unwrap().online;
        ui.horizontal(|ui| {
            ui.heading("Remvia");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let (dot, text) = if online {
                    (Color32::from_rgb(48, 164, 108), "Bereit")
                } else {
                    (Color32::from_rgb(229, 72, 77), "Keine Verbindung zum Server")
                };
                ui.label(RichText::new(text).small());
                ui.label(RichText::new("●").color(dot));
            });
        });
    }

    fn tab_device(&mut self, ui: &mut egui::Ui) {
        let otp = self.state.lock().unwrap().otp.clone();
        ui.label("Nennen Sie diese Daten Ihrem Techniker:");
        ui.add_space(10.0);
        egui::Grid::new("daten").num_columns(2).spacing([16.0, 10.0]).show(ui, |ui| {
            ui.label("Ihre ID");
            ui.horizontal(|ui| {
                ui.label(RichText::new(&self.id).monospace().strong().size(24.0));
                if ui.small_button("Kopieren").clicked() {
                    ui.ctx().copy_text(self.raw_id.clone());
                }
            });
            ui.end_row();
            ui.label("Kennwort");
            ui.horizontal(|ui| {
                let shown = if otp.is_empty() { "…" } else { otp.as_str() };
                ui.label(RichText::new(shown).monospace().strong().size(24.0));
                if ui.small_button("Neu").on_hover_text("Neues Einmal-Kennwort erzeugen").clicked() {
                    emit(&Line::NewOtp);
                }
            });
            ui.end_row();
        });
        ui.add_space(10.0);
        ui.label(RichText::new("Das Kennwort gilt für eine Sitzung und wird danach automatisch erneuert.").small().weak());
        if let Some(c) = self.config() {
            ui.add_space(10.0);
            let access = match (c.password_set, c.confirm) {
                (true, true) => "Zugriff mit dauerhaftem Kennwort, Einmal-Kennwort oder nach Ihrer Bestätigung.",
                (true, false) => "Zugriff mit dauerhaftem Kennwort oder Einmal-Kennwort.",
                (false, true) => "Zugriff mit Einmal-Kennwort oder nach Ihrer Bestätigung.",
                (false, false) => "Zugriff nur mit Einmal-Kennwort.",
            };
            ui.label(RichText::new(access).small());
            if let Some(o) = &c.owner {
                ui.label(RichText::new(format!("Dieses Gerät gehört zum Konto „{o}“.")).small());
            }
        }
    }

    fn tab_connect(&mut self, ui: &mut egui::Ui) {
        ui.label("Mit einem anderen Gerät verbinden:");
        ui.add_space(6.0);
        let mut go = false;
        egui::Grid::new("verbinden").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
            ui.label("Geräte-ID");
            let r = ui.add(egui::TextEdit::singleline(&mut self.connect_id).hint_text("123 456 789").font(egui::TextStyle::Monospace));
            go |= r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            ui.end_row();
            ui.label("Kennwort");
            let r = ui.add(egui::TextEdit::singleline(&mut self.connect_pw).password(true).hint_text("leer = Bestätigung anfragen"));
            go |= r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            ui.end_row();
        });
        ui.checkbox(&mut self.relay, "Immer über den Server verbinden (Relay)");
        if ui.button("Verbinden").clicked() || go {
            let pw = std::mem::take(&mut self.connect_pw);
            let id = self.connect_id.clone();
            self.open_viewer(&id, (!pw.is_empty()).then_some(pw), "");
        }
        ui.add_space(12.0);
        ui.strong("Im lokalen Netz (ohne Server)");
        ui.horizontal(|ui| {
            if ui.add_enabled(!self.lan_busy, egui::Button::new("Geräte suchen")).clicked() {
                self.lan_busy = true;
                self.spawn_bg(|| Bg::Lan(discover_lan(Duration::from_millis(1500))));
            }
            if self.lan_busy {
                ui.spinner();
            }
        });
        if let Some(list) = self.lan.clone() {
            if list.is_empty() {
                ui.label(RichText::new("Keine Geräte gefunden. Auf dem Zielgerät muss „Direktverbindungen im lokalen Netz“ aktiv sein.").small().weak());
            }
            for (r, ip) in list {
                if r.device_id == self.raw_id {
                    continue;
                }
                ui.horizontal(|ui| {
                    ui.label(format!("{} ({}) – {ip}", r.hostname, format_id(&r.device_id)));
                    if ui.small_button("Verbinden").clicked() {
                        let pw = std::mem::take(&mut self.connect_pw);
                        let server = format!("ws://{}", std::net::SocketAddr::new(ip, r.port));
                        self.open_viewer_at(&server, &r.device_id, (!pw.is_empty()).then_some(pw), &r.hostname);
                    }
                });
            }
        }
        ui.horizontal(|ui| {
            ui.label("Direkt (IP/Host)");
            ui.add(egui::TextEdit::singleline(&mut self.direct).hint_text("192.168.1.20").desired_width(160.0));
            if ui.button("Direkt verbinden").on_hover_text("Geräte-ID oben eintragen").clicked() && !self.direct.trim().is_empty() {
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

        if !self.store.recent.is_empty() {
            ui.add_space(12.0);
            ui.strong("Zuletzt verbunden");
            let recent = self.store.recent.clone();
            for r in recent.iter().take(8) {
                ui.horizontal(|ui| {
                    let label = if r.name.is_empty() { format_id(&r.device_id) } else { format!("{} ({})", r.name, format_id(&r.device_id)) };
                    ui.label(label);
                    if ui.small_button("Verbinden").clicked() {
                        self.open_viewer(&r.device_id, None, &r.name);
                    }
                });
            }
        }
    }

    fn tab_book(&mut self, ui: &mut egui::Ui) {
        let Some(base) = self.api_base() else { return };
        let Some(token) = self.token() else {
            ui.label("Melden Sie sich am Server an, um Ihr Adressbuch zu nutzen und dieses Gerät Ihrem Konto zuzuordnen.");
            ui.add_space(8.0);
            match &self.login {
                Some(l) => {
                    ui.label("Bestätigen Sie die Anmeldung im Browser. Code:");
                    ui.label(RichText::new(&l.user_code).monospace().strong().size(22.0));
                    if ui.link(&l.uri).clicked() {
                        store::open_external(&l.uri);
                    }
                    ui.spinner();
                }
                None => {
                    if ui.button("Im Browser anmelden").clicked() {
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
        ui.horizontal(|ui| {
            ui.label(format!("Angemeldet als {}", self.store.username.clone().unwrap_or_default()));
            if ui.small_button("Abmelden").clicked() {
                let (b, t) = (base.clone(), token.clone());
                std::thread::spawn(move || {
                    let _ = http::post(&format!("{b}/api/logout"), Some(&t), &json!({}));
                });
                self.store.token = None;
                self.store.username = None;
                self.store.save();
                self.book = None;
            }
            if ui.small_button("Im Browser bearbeiten").clicked() {
                store::open_external(&format!("{base}/book.html"));
            }
        });
        ui.add(egui::TextEdit::singleline(&mut self.book_filter).hint_text("Suchen …"));
        ui.separator();
        let Some(book) = self.book.clone() else {
            ui.spinner();
            return;
        };
        let filter = self.book_filter.to_lowercase();
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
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
            if rows.is_empty() {
                ui.label(RichText::new("Noch keine Geräte im Adressbuch.").weak());
            }
            for (id, name, online, tags) in rows {
                let hay = format!("{id} {name} {tags}").to_lowercase();
                if !filter.is_empty() && !hay.contains(&filter) {
                    continue;
                }
                ui.horizontal(|ui| {
                    let dot = if online { Color32::from_rgb(48, 164, 108) } else { Color32::GRAY };
                    ui.label(RichText::new("●").color(dot));
                    ui.vertical(|ui| {
                        ui.strong(&name);
                        let meta = if tags.is_empty() { format_id(&id) } else { format!("{} · {tags}", format_id(&id)) };
                        ui.label(RichText::new(meta).small().weak());
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add_enabled(online, egui::Button::new("Verbinden")).clicked() {
                            self.open_viewer(&id, None, &name);
                        }
                    });
                });
                ui.separator();
            }
        });
    }

    fn tab_settings(&mut self, ui: &mut egui::Ui) {
        let Some(c) = self.config() else {
            ui.spinner();
            return;
        };
        if !self.form_loaded {
            self.server = c.server.clone();
            self.upload_dir = c.upload_dir.clone();
            self.form_loaded = true;
        }
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            ui.strong("Zugriff auf dieses Gerät");
            let mut confirm = c.confirm;
            if ui.checkbox(&mut confirm, "Zugriff nach Bestätigung am Gerät erlauben").changed() {
                emit(&Line::SetOptions { confirm: Some(confirm), clipboard: None, files: None, upload_dir: None, lan: None });
            }
            let mut clip = c.clipboard;
            if ui.checkbox(&mut clip, "Zwischenablage-Abgleich erlauben").changed() {
                emit(&Line::SetOptions { confirm: None, clipboard: Some(clip), files: None, upload_dir: None, lan: None });
            }
            let mut files = c.files;
            if ui.checkbox(&mut files, "Dateiübertragung erlauben").changed() {
                emit(&Line::SetOptions { confirm: None, clipboard: None, files: Some(files), upload_dir: None, lan: None });
            }
            let mut lan = c.lan;
            if ui
                .checkbox(&mut lan, "Direktverbindungen im lokalen Netz annehmen")
                .on_hover_text("Andere Remvia-Clients im LAN können sich ohne Server verbinden (Anmeldung wie gewohnt).")
                .changed()
            {
                emit(&Line::SetOptions { confirm: None, clipboard: None, files: None, upload_dir: None, lan: Some(lan) });
            }
            ui.horizontal(|ui| {
                ui.label("Upload-Ordner");
                ui.add(egui::TextEdit::singleline(&mut self.upload_dir).desired_width(260.0));
                if ui.button("Übernehmen").clicked() {
                    emit(&Line::SetOptions { confirm: None, clipboard: None, files: None, upload_dir: Some(self.upload_dir.clone()), lan: None });
                }
            });

            ui.add_space(10.0);
            ui.strong("Dauerhaftes Kennwort (unbeaufsichtigter Zugriff)");
            ui.label(RichText::new(if c.password_set { "Ein Kennwort ist gesetzt." } else { "Kein Kennwort gesetzt." }).small());
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut self.pw1).password(true).hint_text("Neues Kennwort (mind. 8 Zeichen)").desired_width(180.0));
                ui.add(egui::TextEdit::singleline(&mut self.pw2).password(true).hint_text("Wiederholen").desired_width(140.0));
            });
            ui.horizontal(|ui| {
                if ui.button("Kennwort setzen").clicked() {
                    if self.pw1 != self.pw2 {
                        self.error = Some("Die Kennwörter stimmen nicht überein.".into());
                    } else {
                        emit(&Line::SetPassword { password: Some(std::mem::take(&mut self.pw1)) });
                        self.pw2.clear();
                        self.error = None;
                    }
                }
                if c.password_set && ui.button("Kennwort entfernen").clicked() {
                    emit(&Line::SetPassword { password: None });
                }
            });

            ui.add_space(10.0);
            ui.strong("Server");
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut self.server).hint_text("https://remote.example.org").desired_width(300.0));
                if ui.button("Übernehmen").clicked() {
                    emit(&Line::SetServer { url: self.server.clone() });
                }
            });
            if let Some(o) = &c.owner {
                ui.label(RichText::new(format!("Zugeordnet zum Konto „{o}“.")).small());
            }

            ui.add_space(10.0);
            ui.strong("Als Techniker");
            ui.horizontal(|ui| {
                ui.label("Ihr Name");
                if ui.add(egui::TextEdit::singleline(&mut self.viewer_name).hint_text("wird am Gerät angezeigt")).lost_focus() {
                    self.store.viewer_name = self.viewer_name.clone();
                    self.store.save();
                }
            });
            if !self.store.keys.is_empty() && ui.button(format!("Gemerkte Kennwörter löschen ({})", self.store.keys.len())).clicked() {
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
        egui::Panel::top("kopf").show(ui, |ui| {
            ui.add_space(4.0);
            self.header(ui);
            ui.horizontal(|ui| {
                for (tab, label) in [(Tab::Device, "Dieses Gerät"), (Tab::Connect, "Verbinden"), (Tab::Book, "Adressbuch"), (Tab::Settings, "Einstellungen")] {
                    if ui.selectable_label(self.tab == tab, label).clicked() {
                        self.tab = tab;
                        if tab == Tab::Settings {
                            self.form_loaded = false;
                        }
                    }
                }
            });
            ui.add_space(2.0);
        });
        let result = self.state.lock().unwrap().result.clone();
        if self.error.is_some() || result.as_ref().is_some_and(|r| r.2.elapsed() < Duration::from_secs(6)) {
            egui::Panel::bottom("meldung").show(ui, |ui| {
                if let Some(e) = &self.error {
                    ui.label(RichText::new(e).color(Color32::from_rgb(229, 72, 77)));
                } else if let Some((ok, msg, _)) = &result {
                    let col = if *ok { Color32::from_rgb(48, 164, 108) } else { Color32::from_rgb(229, 72, 77) };
                    ui.label(RichText::new(msg).color(col));
                }
            });
            ctx.request_repaint_after(Duration::from_secs(1));
        }
        egui::CentralPanel::default().show(ui, |ui| match self.tab {
            Tab::Device => self.tab_device(ui),
            Tab::Connect => self.tab_connect(ui),
            Tab::Book => self.tab_book(ui),
            Tab::Settings => self.tab_settings(ui),
        });
    }
}
