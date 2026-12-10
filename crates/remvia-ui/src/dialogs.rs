//! Kleine Fenster auf dem ferngewarteten Gerät: Bestätigungsdialog und
//! Sitzungsfenster mit Chat.

use std::{
    io::{BufRead, Write},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

use eframe::egui;
use remvia_proto::UiLine as Line;

pub fn emit(line: &Line) {
    if let Ok(json) = serde_json::to_string(line) {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{json}");
        let _ = out.flush();
    }
}

pub fn options(size: [f32; 2], resizable: bool) -> eframe::NativeOptions {
    let mut opts = base_options(size, resizable);
    opts.viewport = opts.viewport.with_always_on_top();
    opts
}

pub fn base_options(size: [f32; 2], resizable: bool) -> eframe::NativeOptions {
    eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_app_id("remvia")
            .with_title("Remvia Fernwartung")
            .with_inner_size(size)
            .with_min_inner_size([320.0, 160.0])
            .with_resizable(resizable),
        ..Default::default()
    }
}

// ------------------------------------------------------------------ Bestätigung

pub fn run_confirm(viewer: String, code: String, timeout: Duration) -> i32 {
    let allowed = Arc::new(AtomicBool::new(false));
    let allowed2 = allowed.clone();
    let started = Instant::now();

    let res = eframe::run_ui_native("remvia-confirm", options([460.0, 250.0], false), move |ui, _| {
        let ctx = ui.ctx().clone();
        let left = timeout.saturating_sub(started.elapsed());
        if left.is_zero() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        ctx.request_repaint_after(Duration::from_millis(250));

        egui::CentralPanel::default().show(ui, |ui| {
            ui.add_space(4.0);
            ui.heading("Fernwartungs-Anfrage");
            ui.add_space(8.0);
            ui.label(format!(
                "„{viewer}“ möchte auf diesen Computer zugreifen und ihn steuern."
            ));
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.label("Sicherheitscode:");
                ui.label(egui::RichText::new(&code).monospace().strong().size(22.0));
            });
            ui.label(
                egui::RichText::new(
                    "Lassen Sie sich den Code vom Anfragenden nennen. Stimmt er nicht überein, lehnen Sie ab.",
                )
                .small()
                .weak(),
            );
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if ui.button("Ablehnen").clicked() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                let allow = egui::Button::new(egui::RichText::new("Zulassen").strong());
                if ui.add(allow).clicked() {
                    allowed2.store(true, Ordering::SeqCst);
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(egui::RichText::new(format!("{} s", left.as_secs())).weak());
                });
            });
        });
    });
    if let Err(e) = res {
        eprintln!("Dialog konnte nicht angezeigt werden: {e}");
        return 2;
    }
    if allowed.load(Ordering::SeqCst) {
        0
    } else {
        1
    }
}

// ------------------------------------------------------------------ Sitzung

struct ChatMsg {
    mine: bool,
    text: String,
}

struct SessionApp {
    viewer: String,
    messages: Arc<Mutex<Vec<ChatMsg>>>,
    unseen: Arc<AtomicBool>,
    agent_gone: Arc<AtomicBool>,
    input: String,
    ended: bool,
}

impl eframe::App for SessionApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();

        if self.agent_gone.load(Ordering::SeqCst) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if self.unseen.swap(false, Ordering::SeqCst) {
            ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(
                egui::UserAttentionType::Informational,
            ));
        }
        // Fenster schließen = Sitzung beenden
        if ctx.input(|i| i.viewport().close_requested()) && !self.ended {
            self.ended = true;
            emit(&Line::End);
        }

        egui::Panel::top("kopf").show(ui, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("●").color(egui::Color32::from_rgb(229, 72, 77)));
                ui.strong(format!("Fernwartung aktiv: {}", self.viewer));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Sitzung beenden").clicked() && !self.ended {
                        self.ended = true;
                        emit(&Line::End);
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                });
            });
            ui.add_space(4.0);
        });

        egui::Panel::bottom("eingabe").show(ui, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let field = egui::TextEdit::singleline(&mut self.input)
                    .hint_text("Nachricht an den Techniker …")
                    .desired_width(ui.available_width() - 80.0);
                let resp = ui.add(field);
                let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if (ui.button("Senden").clicked() || enter) && !self.input.trim().is_empty() {
                    let text = std::mem::take(&mut self.input);
                    emit(&Line::Chat { text: text.clone() });
                    self.messages.lock().unwrap().push(ChatMsg { mine: true, text });
                    resp.request_focus();
                }
            });
            ui.add_space(4.0);
        });

        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical()
                .stick_to_bottom(true)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    let msgs = self.messages.lock().unwrap();
                    if msgs.is_empty() {
                        ui.label(egui::RichText::new("Noch keine Nachrichten.").weak());
                    }
                    for m in msgs.iter() {
                        let who = if m.mine { "Sie" } else { self.viewer.as_str() };
                        ui.horizontal_wrapped(|ui| {
                            ui.strong(format!("{who}:"));
                            ui.label(&m.text);
                        });
                    }
                });
        });
    }
}

pub fn run_session(viewer: String) -> i32 {
    let messages = Arc::new(Mutex::new(Vec::<ChatMsg>::new()));
    let unseen = Arc::new(AtomicBool::new(false));
    let agent_gone = Arc::new(AtomicBool::new(false));

    let res = eframe::run_native(
        "remvia-session",
        options([420.0, 360.0], true),
        Box::new({
            let messages = messages.clone();
            let unseen = unseen.clone();
            let agent_gone = agent_gone.clone();
            move |cc| {
                // Nachrichten vom Agent lesen
                let ctx = cc.egui_ctx.clone();
                let (m, u, g) = (messages.clone(), unseen.clone(), agent_gone.clone());
                std::thread::spawn(move || {
                    for line in std::io::stdin().lock().lines() {
                        let Ok(line) = line else { break };
                        if let Ok(Line::Chat { text }) = serde_json::from_str::<Line>(&line) {
                            m.lock().unwrap().push(ChatMsg { mine: false, text });
                            u.store(true, Ordering::SeqCst);
                            ctx.request_repaint();
                        }
                    }
                    // stdin geschlossen → Agent hat die Sitzung beendet
                    g.store(true, Ordering::SeqCst);
                    ctx.request_repaint();
                });
                Ok(Box::new(SessionApp {
                    viewer,
                    messages,
                    unseen,
                    agent_gone,
                    input: String::new(),
                    ended: false,
                }))
            }
        }),
    );
    match res {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("Sitzungsfenster konnte nicht angezeigt werden: {e}");
            2
        }
    }
}

