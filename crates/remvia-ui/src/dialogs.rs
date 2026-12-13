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

use crate::theme;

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
        viewport: theme::viewport("Remvia", size).with_min_inner_size([360.0, 220.0]).with_resizable(resizable),
        ..Default::default()
    }
}

// ------------------------------------------------------------------ Bestätigung

pub fn run_confirm(viewer: String, code: String, timeout: Duration) -> i32 {
    let allowed = Arc::new(AtomicBool::new(false));
    let allowed2 = allowed.clone();
    let started = Instant::now();

    let res = eframe::run_ui_native("remvia-confirm", options([440.0, 360.0], false), move |ui, _| {
        let ctx = ui.ctx().clone();
        theme::ensure(&ctx);
        let left = timeout.saturating_sub(started.elapsed());
        if left.is_zero() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        ctx.request_repaint_after(Duration::from_millis(100));
        let p = theme::pal(ui);

        egui::Panel::bottom("aktionen")
            .frame(theme::bar_frame(ui, p.bg).inner_margin(egui::Margin { left: 20, right: 20, top: 4, bottom: 18 }))
            .show_separator_line(false)
            .show(ui, |ui| {
                // Restzeit als feiner Balken
                let frac = left.as_secs_f32() / timeout.as_secs_f32().max(1.0);
                let (bar, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 4.0), egui::Sense::hover());
                ui.painter().rect_filled(bar, 2.0, p.subtle);
                let mut done = bar;
                done.set_width(bar.width() * frac);
                ui.painter().rect_filled(done, 2.0, if frac < 0.25 { p.warn } else { p.accent });
                ui.add_space(4.0);
                ui.label(theme::hint(ui, format!("Wird in {} s automatisch abgelehnt.", left.as_secs().max(1))));
                ui.add_space(8.0);
                ui.columns(2, |cols| {
                    if theme::wide_button(&mut cols[0], "Ablehnen", theme::Kind::Secondary).clicked() {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                    if theme::wide_button(&mut cols[1], "Zulassen", theme::Kind::Primary).clicked() {
                        allowed2.store(true, Ordering::SeqCst);
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                });
            });

        egui::CentralPanel::default().frame(egui::Frame::new().fill(p.bg).inner_margin(egui::Margin::symmetric(20, 18))).show(ui, |ui| {
            ui.horizontal(|ui| {
                theme::logo(ui, 40.0);
                ui.add_space(4.0);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.label(theme::title("Fernwartungs-Anfrage", 18.0));
                    ui.label(theme::muted(ui, format!("{viewer} möchte auf diesen Computer zugreifen.")));
                });
            });
            ui.add_space(14.0);
            theme::card(ui, |ui| {
                ui.vertical_centered(|ui| {
                    theme::section(ui, "Sicherheitscode");
                    ui.add_space(2.0);
                    ui.label(theme::digits(&code, 32.0).color(p.text));
                });
            });
            ui.add_space(10.0);
            ui.label(theme::hint(ui, "Lassen Sie sich den Code vom Anfragenden nennen. Stimmt er nicht überein, lehnen Sie ab."));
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

        let p = theme::pal(ui);
        egui::Panel::top("kopf").frame(theme::bar_frame(ui, p.surface)).show(ui, |ui| {
            ui.horizontal(|ui| {
                theme::pill(ui, p.danger, "Live", true);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    ui.label(theme::strong("Fernwartung aktiv"));
                    ui.label(theme::hint(ui, &self.viewer));
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if theme::small_button(ui, "Beenden", theme::Kind::Danger).clicked() && !self.ended {
                        self.ended = true;
                        emit(&Line::End);
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                });
            });
        });

        egui::Panel::bottom("eingabe").frame(theme::bar_frame(ui, p.surface)).show(ui, |ui| {
            ui.horizontal(|ui| {
                let field = theme::input(&mut self.input)
                    .hint_text("Nachricht an den Techniker …")
                    .desired_width(ui.available_width() - 84.0);
                let resp = ui.add(field);
                let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                let send = theme::button(ui, "Senden", theme::Kind::Primary).clicked();
                if (send || enter) && !self.input.trim().is_empty() {
                    let text = std::mem::take(&mut self.input);
                    emit(&Line::Chat { text: text.clone() });
                    self.messages.lock().unwrap().push(ChatMsg { mine: true, text });
                    resp.request_focus();
                }
            });
        });

        egui::CentralPanel::default().frame(egui::Frame::new().fill(p.bg).inner_margin(egui::Margin::symmetric(14, 12))).show(ui, |ui| {
            let msgs = self.messages.lock().unwrap();
            if msgs.is_empty() {
                ui.centered_and_justified(|ui| {
                    ui.label(theme::muted(ui, "Hier erscheinen Nachrichten des Technikers."));
                });
                return;
            }
            egui::ScrollArea::vertical().stick_to_bottom(true).auto_shrink([false, false]).show(ui, |ui| {
                for m in msgs.iter() {
                    theme::bubble(ui, m.mine, if m.mine { "Sie" } else { self.viewer.as_str() }, &m.text);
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
        options([420.0, 480.0], true),
        Box::new({
            let messages = messages.clone();
            let unseen = unseen.clone();
            let agent_gone = agent_gone.clone();
            move |cc| {
                theme::install(&cc.egui_ctx);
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

