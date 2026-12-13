//! Gestaltung aller Remvia-Fenster: Schrift (Inter), Farben für helles und
//! dunkles System-Theme sowie wiederkehrende Bausteine (Karten, Schalter,
//! Schaltflächen, Reiter, Logo).

use std::sync::Arc;

use eframe::egui::{
    self, vec2, Align2, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin, Pos2, Rect,
    Response, RichText, Sense, Shadow, Stroke, StrokeKind, TextStyle, Theme, Ui, Vec2,
};

const SEMIBOLD: &str = "semibold";

// ------------------------------------------------------------------ Farben

/// Farbpalette für ein Theme.
#[derive(Clone, Copy)]
pub struct Pal {
    pub bg: Color32,
    pub surface: Color32,
    pub subtle: Color32,
    pub subtle_hover: Color32,
    pub border: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub faint: Color32,
    pub accent: Color32,
    pub accent_hover: Color32,
    pub accent_press: Color32,
    pub success: Color32,
    pub danger: Color32,
    pub warn: Color32,
    pub field: Color32,
}

const fn hex(v: u32) -> Color32 {
    Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
}

pub const DARK: Pal = Pal {
    bg: hex(0x111214),
    surface: hex(0x1a1c1f),
    subtle: hex(0x24272b),
    subtle_hover: hex(0x2d3035),
    border: hex(0x2e3136),
    text: hex(0xeceef0),
    muted: hex(0xa3a9b1),
    faint: hex(0x6f757e),
    accent: hex(0x5f7bff),
    accent_hover: hex(0x7088ff),
    accent_press: hex(0x5069ef),
    success: hex(0x3dd68c),
    danger: hex(0xff6369),
    warn: hex(0xffc53d),
    field: hex(0x141518),
};

pub const LIGHT: Pal = Pal {
    bg: hex(0xf3f4f6),
    surface: hex(0xffffff),
    subtle: hex(0xeceef1),
    subtle_hover: hex(0xe2e5e9),
    border: hex(0xdcdfe4),
    text: hex(0x1b1e22),
    muted: hex(0x5d646e),
    faint: hex(0x8c929b),
    accent: hex(0x4a67f0),
    accent_hover: hex(0x3f5be0),
    accent_press: hex(0x3550cc),
    success: hex(0x23935c),
    danger: hex(0xd93a40),
    warn: hex(0xa86200),
    field: hex(0xffffff),
};

/// Palette des aktuellen Themes.
pub fn pal(ui: &Ui) -> Pal {
    if ui.visuals().dark_mode {
        DARK
    } else {
        LIGHT
    }
}

// ------------------------------------------------------------------ Einrichtung

/// Schrift und Stil für beide Themes setzen; das System-Theme entscheidet.
pub fn install(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    fonts.font_data.insert("inter".into(), Arc::new(FontData::from_static(include_bytes!("../assets/fonts/Inter-Regular.ttf"))));
    fonts
        .font_data
        .insert("inter-semibold".into(), Arc::new(FontData::from_static(include_bytes!("../assets/fonts/Inter-SemiBold.ttf"))));
    let fallback = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    fonts.families.entry(FontFamily::Proportional).or_default().insert(0, "inter".into());
    let mut semi = vec!["inter-semibold".to_string()];
    semi.extend(fallback);
    fonts.families.insert(FontFamily::Name(SEMIBOLD.into()), semi);
    fonts.families.entry(FontFamily::Monospace).or_default().push("inter".into());
    ctx.set_fonts(fonts);

    ctx.set_style_of(Theme::Dark, style(&DARK, true));
    ctx.set_style_of(Theme::Light, style(&LIGHT, false));
    ctx.set_theme(egui::ThemePreference::System);
}

/// Für Fenster ohne Erzeugungs-Callback: einmalig beim ersten Bild.
pub fn ensure(ctx: &egui::Context) {
    let id = egui::Id::unique("remvia-theme");
    if !ctx.data(|d| d.get_temp::<bool>(id).unwrap_or(false)) {
        install(ctx);
        ctx.data_mut(|d| d.insert_temp(id, true));
    }
}

fn style(p: &Pal, dark: bool) -> egui::Style {
    let mut s = egui::Style { visuals: if dark { egui::Visuals::dark() } else { egui::Visuals::light() }, ..Default::default() };

    s.text_styles = [
        (TextStyle::Small, FontId::proportional(12.0)),
        (TextStyle::Body, FontId::proportional(14.0)),
        (TextStyle::Button, FontId::proportional(14.0)),
        (TextStyle::Heading, FontId::new(20.0, FontFamily::Name(SEMIBOLD.into()))),
        (TextStyle::Monospace, FontId::monospace(13.0)),
    ]
    .into();

    let sp = &mut s.spacing;
    sp.item_spacing = vec2(8.0, 8.0);
    sp.button_padding = vec2(12.0, 6.0);
    sp.interact_size = vec2(32.0, 30.0);
    sp.window_margin = Margin::same(14);
    sp.menu_margin = Margin::same(6);
    sp.icon_width = 16.0;
    sp.icon_width_inner = 9.0;
    sp.icon_spacing = 8.0;
    sp.combo_height = 300.0;

    let v = &mut s.visuals;
    let radius = CornerRadius::same(8);
    v.panel_fill = p.bg;
    v.window_fill = p.surface;
    v.window_stroke = Stroke::new(1.0, p.border);
    v.window_corner_radius = CornerRadius::same(12);
    v.menu_corner_radius = CornerRadius::same(10);
    let shadow = Shadow { offset: [0, 8], blur: 24, spread: 0, color: Color32::from_black_alpha(if dark { 110 } else { 40 }) };
    v.window_shadow = shadow;
    v.popup_shadow = shadow;
    v.extreme_bg_color = p.field;
    v.text_edit_bg_color = Some(p.field);
    v.faint_bg_color = p.subtle;
    v.hyperlink_color = p.accent;
    v.warn_fg_color = p.warn;
    v.error_fg_color = p.danger;
    v.selection.bg_fill = p.accent.gamma_multiply(if dark { 0.35 } else { 0.22 });
    v.selection.stroke = Stroke::new(1.5, p.accent);
    v.text_cursor.stroke = Stroke::new(2.0, p.accent);

    let w = &mut v.widgets;
    w.noninteractive.bg_fill = p.surface;
    w.noninteractive.weak_bg_fill = p.surface;
    w.noninteractive.bg_stroke = Stroke::new(1.0, p.border);
    w.noninteractive.fg_stroke = Stroke::new(1.0, p.text);
    w.noninteractive.corner_radius = radius;

    w.inactive.bg_fill = p.subtle;
    w.inactive.weak_bg_fill = p.subtle;
    w.inactive.bg_stroke = Stroke::new(1.0, p.border);
    w.inactive.fg_stroke = Stroke::new(1.0, p.text);
    w.inactive.corner_radius = radius;
    w.inactive.expansion = 0.0;

    w.hovered.bg_fill = p.subtle_hover;
    w.hovered.weak_bg_fill = p.subtle_hover;
    w.hovered.bg_stroke = Stroke::new(1.0, p.faint);
    w.hovered.fg_stroke = Stroke::new(1.0, p.text);
    w.hovered.corner_radius = radius;
    w.hovered.expansion = 0.0;

    w.active.bg_fill = p.subtle_hover;
    w.active.weak_bg_fill = p.subtle_hover;
    w.active.bg_stroke = Stroke::new(1.0, p.accent);
    w.active.fg_stroke = Stroke::new(1.0, p.text);
    w.active.corner_radius = radius;
    w.active.expansion = 0.0;

    w.open = w.hovered;
    s
}

// ------------------------------------------------------------------ Text

pub fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(SEMIBOLD.into()))
}

/// Halbfetter Text.
pub fn strong(text: impl Into<String>) -> RichText {
    RichText::new(text).family(FontFamily::Name(SEMIBOLD.into()))
}

/// Überschrift in gegebener Größe.
pub fn title(text: impl Into<String>, size: f32) -> RichText {
    strong(text).size(size)
}

/// Zurückhaltender Begleittext.
pub fn muted(ui: &Ui, text: impl Into<String>) -> RichText {
    RichText::new(text).color(pal(ui).muted)
}

/// Kleiner, zurückhaltender Hinweis.
pub fn hint(ui: &Ui, text: impl Into<String>) -> RichText {
    RichText::new(text).size(12.5).color(pal(ui).muted)
}

/// Große Ziffernfolge (Geräte-ID, Kennwort, Sicherheitscode).
pub fn digits(text: impl Into<String>, size: f32) -> RichText {
    strong(text).size(size).extra_letter_spacing(size * 0.06)
}

/// Kleine Abschnittsüberschrift in Versalien.
pub fn section(ui: &mut Ui, text: &str) {
    let c = pal(ui).faint;
    ui.label(strong(text.to_uppercase()).size(11.5).color(c).extra_letter_spacing(0.8));
}

// ------------------------------------------------------------------ Flächen

/// Karte: helle bzw. abgesetzte Fläche mit Rahmen über die volle Breite.
pub fn card<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    let p = pal(ui);
    egui::Frame::new()
        .fill(p.surface)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(16))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

/// Rahmen für Kopf- und Fußleisten.
pub fn bar_frame(ui: &Ui, fill: Color32) -> egui::Frame {
    let _ = ui;
    egui::Frame::new().fill(fill).inner_margin(Margin::symmetric(16, 10))
}

/// Feine Trennlinie.
pub fn divider(ui: &mut Ui) {
    let c = pal(ui).border;
    let w = ui.available_width();
    let (r, _) = ui.allocate_exact_size(vec2(w, 1.0), Sense::hover());
    ui.painter().rect_filled(r, 0.0, c);
}

// ------------------------------------------------------------------ Schaltflächen

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    /// Hauptaktion (Akzentfarbe).
    Primary,
    /// Normale Aktion.
    Secondary,
    /// Nur Text, Fläche beim Überfahren.
    Ghost,
    /// Zerstörerische Aktion, rot gefüllt.
    Danger,
    /// Zerstörerische Aktion, zurückhaltend.
    DangerSoft,
    /// Eingeschalteter Umschalter (z. B. offenes Seitenfeld).
    Active,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Size {
    Normal,
    Small,
}

pub fn button(ui: &mut Ui, text: &str, kind: Kind) -> Response {
    button_ex(ui, text, kind, Size::Normal, None)
}

pub fn small_button(ui: &mut Ui, text: &str, kind: Kind) -> Response {
    button_ex(ui, text, kind, Size::Small, None)
}

/// Schaltfläche über die volle verfügbare Breite.
pub fn wide_button(ui: &mut Ui, text: &str, kind: Kind) -> Response {
    let w = ui.available_width();
    button_ex(ui, text, kind, Size::Normal, Some(w))
}

pub fn button_ex(ui: &mut Ui, text: &str, kind: Kind, size: Size, width: Option<f32>) -> Response {
    let p = pal(ui);
    let (h, pad, font) = match size {
        Size::Normal => (34.0, 14.0, semibold(14.0)),
        Size::Small => (28.0, 10.0, semibold(13.0)),
    };
    let galley = ui.painter().layout_no_wrap(text.to_owned(), font, Color32::PLACEHOLDER);
    let w = width.unwrap_or(galley.size().x + pad * 2.0).max(h);
    let (rect, resp) = ui.allocate_exact_size(vec2(w, h), Sense::click());
    let enabled = ui.is_enabled();
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, text));
    if ui.is_rect_visible(rect) {
        let hov = enabled && resp.hovered();
        let down = enabled && resp.is_pointer_button_down_on();
        let pick = |base: Color32, h: Color32, d: Color32| if down { d } else if hov { h } else { base };
        let (fill, fg, stroke) = match kind {
            Kind::Primary => (pick(p.accent, p.accent_hover, p.accent_press), Color32::WHITE, Stroke::NONE),
            Kind::Secondary => (pick(p.subtle, p.subtle_hover, p.border), p.text, Stroke::new(1.0, p.border)),
            Kind::Ghost => (pick(Color32::TRANSPARENT, p.subtle, p.subtle_hover), p.text, Stroke::NONE),
            Kind::Danger => {
                let d = p.danger;
                (pick(d, d.gamma_multiply(0.88), d.gamma_multiply(0.76)), Color32::WHITE, Stroke::NONE)
            }
            Kind::DangerSoft => {
                let d = p.danger;
                (pick(d.gamma_multiply(0.12), d.gamma_multiply(0.2), d.gamma_multiply(0.28)), d, Stroke::NONE)
            }
            Kind::Active => {
                let c = p.accent;
                (pick(c.gamma_multiply(0.16), c.gamma_multiply(0.24), c.gamma_multiply(0.32)), c, Stroke::new(1.0, c.gamma_multiply(0.5)))
            }
        };
        let a = if enabled { 1.0 } else { 0.4 };
        let painter = ui.painter();
        painter.rect(rect, CornerRadius::same(8), fill.gamma_multiply(a), stroke, StrokeKind::Inside);
        let pos = rect.center() - galley.size() / 2.0;
        painter.galley_with_override_text_color(pos, galley, fg.gamma_multiply(a));
        if resp.has_focus() {
            painter.rect_stroke(rect.expand(2.0), CornerRadius::same(10), Stroke::new(2.0, p.accent.gamma_multiply(0.6)), StrokeKind::Outside);
        }
    }
    if enabled {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    }
}

// ------------------------------------------------------------------ Eingaben

/// Einzeiliges Eingabefeld mit großzügigem Innenabstand.
pub fn input(text: &mut String) -> egui::TextEdit<'_> {
    egui::TextEdit::singleline(text).margin(Margin::symmetric(10, 8))
}

/// Schalter (An/Aus) im Stil moderner Betriebssysteme.
pub fn toggle(ui: &mut Ui, on: &mut bool) -> Response {
    let p = pal(ui);
    let size = vec2(38.0, 22.0);
    let (rect, mut resp) = ui.allocate_exact_size(size, Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    let enabled = ui.is_enabled();
    let state = *on;
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Switch, enabled, state, ""));
    if ui.is_rect_visible(rect) {
        let t = ui.ctx().animate_bool_responsive(resp.id, *on);
        let off = if resp.hovered() { p.faint } else { p.border.lerp_to_gamma(p.faint, 0.5) };
        let bg = off.lerp_to_gamma(p.accent, t);
        let a = if enabled { 1.0 } else { 0.4 };
        let painter = ui.painter();
        painter.rect_filled(rect, CornerRadius::same(11), bg.gamma_multiply(a));
        let r = 8.0;
        let x = egui::lerp((rect.left() + 11.0)..=(rect.right() - 11.0), t);
        painter.circle_filled(Pos2::new(x, rect.center().y + 0.5), r + 0.5, Color32::from_black_alpha(40));
        painter.circle_filled(Pos2::new(x, rect.center().y), r, Color32::WHITE.gamma_multiply(a));
        if resp.has_focus() {
            painter.rect_stroke(rect.expand(2.0), CornerRadius::same(13), Stroke::new(2.0, p.accent.gamma_multiply(0.6)), StrokeKind::Outside);
        }
    }
    if enabled {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    }
}

/// Einstellungszeile: Titel und Erklärung links, Schalter rechts. Liefert
/// `true`, wenn der Wert geändert wurde.
pub fn setting(ui: &mut Ui, value: &mut bool, title: &str, hint_text: &str) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        let text_w = (ui.available_width() - 54.0).max(80.0);
        ui.allocate_ui_with_layout(vec2(text_w, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.label(strong(title));
            if !hint_text.is_empty() {
                ui.label(hint(ui, hint_text));
            }
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            changed = toggle(ui, value).changed();
        });
    });
    changed
}

// ------------------------------------------------------------------ Reiter

/// Segmentierte Reiterleiste über die volle Breite mit gleitender Markierung.
pub fn tabs<T: PartialEq + Copy>(ui: &mut Ui, current: &mut T, items: &[(T, &str)]) -> bool {
    let p = pal(ui);
    let h = 36.0;
    let pad = 3.0;
    let (outer, _) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::hover());
    let n = items.len().max(1) as f32;
    let w = (outer.width() - pad * 2.0) / n;
    let painter = ui.painter().clone();
    painter.rect_filled(outer, CornerRadius::same(10), p.subtle);

    let sel = items.iter().position(|(v, _)| v == current).unwrap_or(0) as f32;
    let id = ui.scope_id().with("tabs-indicator");
    let x = ui.ctx().animate_value_with_time(id, sel, 0.12);
    let ind = Rect::from_min_size(outer.min + vec2(pad + x * w, pad), vec2(w, h - pad * 2.0));
    painter.rect(ind, CornerRadius::same(8), p.surface, Stroke::new(1.0, p.border), StrokeKind::Inside);

    let mut changed = false;
    for (i, (value, label)) in items.iter().enumerate() {
        let r = Rect::from_min_size(outer.min + vec2(pad + i as f32 * w, pad), vec2(w, h - pad * 2.0));
        let resp = ui.interact(r, ui.scope_id().with(("tab", i)), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
        let selected = value == current;
        resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Tab, true, selected, *label));
        if resp.clicked() && !selected {
            *current = *value;
            changed = true;
        }
        let color = if selected { p.text } else if resp.hovered() { p.text.gamma_multiply(0.85) } else { p.muted };
        painter.text(r.center(), Align2::CENTER_CENTER, *label, semibold(13.5), color);
    }
    changed
}

// ------------------------------------------------------------------ Kennzeichen

/// Statusplakette mit Punkt, z. B. „Bereit“.
pub fn pill(ui: &mut Ui, color: Color32, text: &str, pulse: bool) -> Response {
    let font = semibold(12.5);
    let galley = ui.painter().layout_no_wrap(text.to_owned(), font, color);
    let size = vec2(galley.size().x + 30.0, 24.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(12), color.gamma_multiply(0.14));
    let dot = Pos2::new(rect.left() + 13.0, rect.center().y);
    if pulse {
        let t = (ui.input(|i| i.time) * 1.6).fract() as f32;
        painter.circle_filled(dot, 3.5 + 4.0 * t, color.gamma_multiply(0.45 * (1.0 - t)));
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(33));
    }
    painter.circle_filled(dot, 3.5, color);
    painter.galley(Pos2::new(rect.left() + 22.0, rect.center().y - galley.size().y / 2.0), galley, color);
    resp
}

/// Rundes Symbol mit Anfangsbuchstaben und optionalem Online-Punkt.
pub fn avatar(ui: &mut Ui, name: &str, online: Option<bool>) {
    let p = pal(ui);
    let (rect, _) = ui.allocate_exact_size(vec2(36.0, 36.0), Sense::hover());
    let painter = ui.painter();
    let hue = name.bytes().fold(0u32, |a, b| a.wrapping_mul(31).wrapping_add(b as u32));
    let palette = [p.accent, hex(0x12a594), hex(0xe5484d), hex(0xf76b15), hex(0x8e4ec6), hex(0x0090ff), hex(0x46a758)];
    let c = palette[(hue as usize) % palette.len()];
    painter.rect_filled(rect, CornerRadius::same(10), c.gamma_multiply(0.18));
    let initial: String = name.chars().find(|c| c.is_alphanumeric()).map(|c| c.to_uppercase().collect()).unwrap_or_else(|| "?".into());
    painter.text(rect.center(), Align2::CENTER_CENTER, initial, semibold(15.0), c);
    if let Some(on) = online {
        let dot = rect.right_bottom() - vec2(3.0, 3.0);
        painter.circle_filled(dot, 6.0, p.surface);
        painter.circle_filled(dot, 4.0, if on { p.success } else { p.faint });
    }
}

/// Listenzeile für ein Gerät: Symbol, Name, Zusatz, Schaltfläche rechts.
/// Liefert `true`, wenn „Verbinden“ geklickt wurde.
pub fn device_row(ui: &mut Ui, name: &str, meta: &str, online: Option<bool>, enabled: bool) -> bool {
    let mut go = false;
    ui.horizontal(|ui| {
        avatar(ui, name, online);
        ui.add_space(2.0);
        let text_w = (ui.available_width() - 110.0).max(60.0);
        ui.allocate_ui_with_layout(vec2(text_w, 36.0), egui::Layout::top_down(egui::Align::Min), |ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            ui.add(egui::Label::new(strong(name)).truncate());
            ui.add(egui::Label::new(hint(ui, meta)).truncate());
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.add_enabled_ui(enabled, |ui| {
                go = small_button(ui, "Verbinden", Kind::Secondary).clicked();
            });
        });
    });
    go
}

/// Zeile mit Häkchen (erfüllt) oder Strich (nicht erfüllt).
pub fn check_line(ui: &mut Ui, ok: bool, text: &str) {
    let p = pal(ui);
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::hover());
        let painter = ui.painter();
        let c = rect.center();
        if ok {
            painter.circle_filled(c, 9.0, p.success.gamma_multiply(0.18));
            let stroke = Stroke::new(2.0, p.success);
            painter.line_segment([c + vec2(-4.0, 0.2), c + vec2(-1.2, 3.0)], stroke);
            painter.line_segment([c + vec2(-1.2, 3.0), c + vec2(4.2, -2.6)], stroke);
        } else {
            painter.circle_filled(c, 9.0, p.subtle);
            painter.line_segment([c + vec2(-3.5, 0.0), c + vec2(3.5, 0.0)], Stroke::new(2.0, p.faint));
        }
        ui.label(RichText::new(text).color(if ok { p.text } else { p.muted }));
    });
}

// ------------------------------------------------------------------ Chat

/// Sprechblase: eigene Nachrichten rechts in Akzentfarbe, fremde links.
pub fn bubble(ui: &mut Ui, mine: bool, who: &str, text: &str) {
    let p = pal(ui);
    let max = (ui.available_width() * 0.8).max(120.0);
    let layout = if mine { egui::Layout::right_to_left(egui::Align::Min) } else { egui::Layout::left_to_right(egui::Align::Min) };
    ui.with_layout(layout, |ui| {
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 3.0;
            let align = if mine { egui::Align::Max } else { egui::Align::Min };
            ui.with_layout(egui::Layout::top_down(align), |ui| {
                ui.label(RichText::new(who).size(11.5).color(p.faint));
                let (fill, fg, stroke) = if mine { (p.accent, Color32::WHITE, Stroke::NONE) } else { (p.surface, p.text, Stroke::new(1.0, p.border)) };
                let r = 12;
                let corner = if mine { CornerRadius { nw: r, ne: 4, sw: r, se: r } } else { CornerRadius { nw: 4, ne: r, sw: r, se: r } };
                egui::Frame::new().fill(fill).stroke(stroke).corner_radius(corner).inner_margin(Margin::symmetric(12, 8)).show(ui, |ui| {
                    ui.set_max_width(max);
                    ui.add(egui::Label::new(RichText::new(text).color(fg)).wrap());
                });
            });
        });
    });
    ui.add_space(4.0);
}

// ------------------------------------------------------------------ Meldungen

/// Schwebende Meldung am unteren Fensterrand.
pub fn toast(ctx: &egui::Context, ok: bool, text: &str) {
    egui::Area::new(egui::Id::unique("remvia-toast"))
        .anchor(Align2::CENTER_BOTTOM, vec2(0.0, -16.0))
        .order(egui::Order::Foreground)
        .interactable(false)
        .show(ctx, |ui| {
            let p = pal(ui);
            let c = if ok { p.success } else { p.danger };
            egui::Frame::new()
                .fill(p.surface)
                .stroke(Stroke::new(1.0, c.gamma_multiply(0.6)))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::symmetric(14, 10))
                .shadow(ui.visuals().popup_shadow)
                .show(ui, |ui| {
                    ui.set_max_width(440.0);
                    ui.horizontal(|ui| {
                        ui.label(strong(if ok { "✔" } else { "⚠" }).color(c));
                        ui.label(RichText::new(text).color(p.text));
                    });
                });
        });
}

// ------------------------------------------------------------------ Logo

/// Logo-Geometrie in einem 64er-Raster (wie `assets/remvia.svg`).
mod glyph {
    pub const SCREEN: [f32; 4] = [13.0, 15.0, 51.0, 42.0];
    pub const SCREEN_R: f32 = 5.0;
    pub const STROKE: f32 = 4.0;
    pub const NECK: [f32; 4] = [30.0, 42.0, 34.0, 48.0];
    pub const BASE: [f32; 3] = [23.0, 41.0, 49.0];
    /// Spitze, links unten, Kerbe links, Schaft links, Schaft rechts, Kerbe rechts, Flügel rechts.
    pub const CURSOR: [(f32, f32); 7] =
        [(28.0, 18.0), (28.0, 35.0), (31.5, 32.7), (34.3, 38.6), (37.8, 36.3), (35.0, 30.4), (40.4, 30.4)];
    pub const TOP: u32 = 0x7a92ff;
    pub const BOTTOM: u32 = 0x4362f0;
}

/// Zeichnet das Remvia-Logo in der gegebenen Kantenlänge.
pub fn logo(ui: &mut Ui, size: f32) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    let painter = ui.painter();
    let s = size / 64.0;
    let at = |x: f32, y: f32| rect.min + vec2(x * s, y * s);
    let bg = Rect::from_min_max(at(2.0, 2.0), at(62.0, 62.0));
    let radius = (14.0 * s).round().clamp(0.0, 255.0) as u8;
    painter.rect_filled(bg, CornerRadius::same(radius), hex(glyph::BOTTOM));
    // Leichter Verlauf: obere Hälfte heller.
    let top = Rect::from_min_max(bg.min, Pos2::new(bg.max.x, bg.center().y));
    painter.rect_filled(top, CornerRadius { nw: radius, ne: radius, sw: 0, se: 0 }, hex(glyph::TOP).gamma_multiply(0.5));
    let white = Color32::WHITE;
    let [x0, y0, x1, y1] = glyph::SCREEN;
    let screen = Rect::from_min_max(at(x0, y0), at(x1, y1));
    painter.rect_stroke(screen, CornerRadius::same((glyph::SCREEN_R * s) as u8), Stroke::new(glyph::STROKE * s, white), StrokeKind::Middle);
    let [nx0, ny0, nx1, ny1] = glyph::NECK;
    painter.rect_filled(Rect::from_min_max(at(nx0, ny0), at(nx1, ny1)), 0.0, white);
    let [bx0, bx1, by] = glyph::BASE;
    painter.line_segment([at(bx0, by), at(bx1, by)], Stroke::new(glyph::STROKE * s, white));
    painter.circle_filled(at(bx0, by), glyph::STROKE * s / 2.0, white);
    painter.circle_filled(at(bx1, by), glyph::STROKE * s / 2.0, white);
    // Der Mauszeiger ist nicht konvex: zwei Dreiecke für den Kopf, ein
    // Parallelogramm für den Schaft (die linke Kerbe liegt auf der Kante).
    let c = glyph::CURSOR.map(|(x, y)| at(x, y));
    for part in [vec![c[0], c[1], c[5]], vec![c[0], c[5], c[6]], vec![c[2], c[3], c[4], c[5]]] {
        painter.add(egui::Shape::convex_polygon(part, white, Stroke::NONE));
    }
    resp
}

/// Fenstersymbol (RGBA) aus derselben Geometrie, mit 4×4-Überabtastung.
pub fn icon() -> egui::IconData {
    const N: usize = 128;
    egui::IconData { rgba: icon_rgba(N), width: N as u32, height: N as u32 }
}

/// Logo als RGBA-Bild mit `n`×`n` Pixeln (auch für den Infobereich).
pub fn icon_rgba(n: usize) -> Vec<u8> {
    let s = n as f32 / 64.0;
    let mut rgba = vec![0u8; n * n * 4];
    let (top, bottom) = (hex(glyph::TOP), hex(glyph::BOTTOM));
    for py in 0..n {
        for px in 0..n {
            let (mut r, mut g, mut b, mut a) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
            for sy in 0..4 {
                for sx in 0..4 {
                    let x = (px as f32 + (sx as f32 + 0.5) / 4.0) / s;
                    let y = (py as f32 + (sy as f32 + 0.5) / 4.0) / s;
                    if !in_round_rect(x, y, [2.0, 2.0, 62.0, 62.0], 14.0) {
                        continue;
                    }
                    let c = if in_glyph(x, y) { Color32::WHITE } else { bottom.lerp_to_gamma(top, 1.0 - (y - 2.0) / 60.0) };
                    r += c.r() as f32;
                    g += c.g() as f32;
                    b += c.b() as f32;
                    a += 1.0;
                }
            }
            let i = (py * n + px) * 4;
            if a > 0.0 {
                rgba[i] = (r / a) as u8;
                rgba[i + 1] = (g / a) as u8;
                rgba[i + 2] = (b / a) as u8;
                rgba[i + 3] = (a / 16.0 * 255.0) as u8;
            }
        }
    }
    rgba
}

fn in_round_rect(x: f32, y: f32, [x0, y0, x1, y1]: [f32; 4], r: f32) -> bool {
    if x < x0 || x > x1 || y < y0 || y > y1 {
        return false;
    }
    let cx = x.clamp(x0 + r, x1 - r);
    let cy = y.clamp(y0 + r, y1 - r);
    (x - cx).powi(2) + (y - cy).powi(2) <= r * r
}

fn in_glyph(x: f32, y: f32) -> bool {
    let h = glyph::STROKE / 2.0;
    let [x0, y0, x1, y1] = glyph::SCREEN;
    let r = glyph::SCREEN_R;
    let ring = in_round_rect(x, y, [x0 - h, y0 - h, x1 + h, y1 + h], r + h) && !in_round_rect(x, y, [x0 + h, y0 + h, x1 - h, y1 - h], (r - h).max(0.5));
    let [nx0, ny0, nx1, ny1] = glyph::NECK;
    let neck = (nx0..=nx1).contains(&x) && (ny0..=ny1).contains(&y);
    let [bx0, bx1, by] = glyph::BASE;
    let base = (y - by).abs() <= h && (bx0..=bx1).contains(&x) || (x - bx0).powi(2) + (y - by).powi(2) <= h * h || (x - bx1).powi(2) + (y - by).powi(2) <= h * h;
    ring || neck || base || in_polygon(x, y, &glyph::CURSOR)
}

fn in_polygon(x: f32, y: f32, pts: &[(f32, f32)]) -> bool {
    let mut inside = false;
    let mut j = pts.len() - 1;
    for i in 0..pts.len() {
        let (xi, yi) = pts[i];
        let (xj, yj) = pts[j];
        if (yi > y) != (yj > y) && x < (xj - xi) * (y - yi) / (yj - yi) + xi {
            inside = !inside;
        }
        j = i;
    }
    inside
}

// ------------------------------------------------------------------ Fenster

/// Grundeinstellungen für alle Fenster.
pub fn viewport(title: &str, size: [f32; 2]) -> egui::ViewportBuilder {
    egui::ViewportBuilder::default()
        .with_app_id("remvia")
        .with_title(title)
        .with_inner_size(size)
        .with_icon(Arc::new(icon()))
}
