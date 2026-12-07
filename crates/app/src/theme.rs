//! Colours and shared widgets.

use eframe::egui::{self, Color32, CornerRadius, FontId, Margin, RichText, Stroke, TextStyle, Ui};

pub const ACCENT: Color32 = Color32::from_rgb(20, 184, 166);
pub const ACCENT_DIM: Color32 = Color32::from_rgb(15, 118, 110);
pub const BG: Color32 = Color32::from_rgb(16, 19, 23);
pub const SIDEBAR: Color32 = Color32::from_rgb(12, 14, 18);
pub const CARD: Color32 = Color32::from_rgb(24, 28, 34);
pub const BORDER: Color32 = Color32::from_rgb(38, 44, 52);
pub const TEXT: Color32 = Color32::from_rgb(226, 232, 240);
pub const MUTED: Color32 = Color32::from_rgb(140, 150, 165);
pub const WARN: Color32 = Color32::from_rgb(245, 158, 11);
pub const DANGER: Color32 = Color32::from_rgb(239, 68, 68);
pub const OK: Color32 = Color32::from_rgb(34, 197, 94);

pub fn apply(ctx: &egui::Context) {
    let mut v = egui::Visuals::dark();
    v.panel_fill = BG;
    v.window_fill = CARD;
    v.window_stroke = Stroke::new(1.0_f32,BORDER);
    v.extreme_bg_color = Color32::from_rgb(10, 12, 15);
    v.faint_bg_color = Color32::from_rgb(21, 25, 30);
    v.override_text_color = Some(TEXT);
    v.hyperlink_color = ACCENT;
    v.selection.bg_fill = ACCENT_DIM;
    v.selection.stroke = Stroke::new(1.0_f32,Color32::WHITE);
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32,BORDER);
    v.widgets.inactive.corner_radius = CornerRadius::same(6);
    v.widgets.hovered.corner_radius = CornerRadius::same(6);
    v.widgets.active.corner_radius = CornerRadius::same(6);
    v.window_corner_radius = CornerRadius::same(12);
    ctx.set_visuals(v);
    ctx.style_mut(|s| {
        s.spacing.item_spacing = egui::vec2(8.0, 6.0);
        s.spacing.button_padding = egui::vec2(12.0, 5.0);
        s.spacing.interact_size.y = 26.0;
        s.text_styles.insert(TextStyle::Body, FontId::proportional(14.5));
        s.text_styles.insert(TextStyle::Button, FontId::proportional(14.5));
        s.text_styles.insert(TextStyle::Small, FontId::proportional(12.0));
        s.text_styles.insert(TextStyle::Heading, FontId::proportional(24.0));
        s.text_styles.insert(TextStyle::Monospace, FontId::monospace(13.0));
    });
}

pub fn card<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    egui::Frame::new()
        .fill(CARD)
        .stroke(Stroke::new(1.0_f32,BORDER))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(14))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

pub fn primary(ui: &mut Ui, text: &str, enabled: bool) -> egui::Response {
    let b = egui::Button::new(RichText::new(text).color(Color32::WHITE).strong().size(15.0))
        .fill(if enabled { ACCENT_DIM } else { BORDER })
        .min_size(egui::vec2(130.0, 36.0));
    ui.add_enabled(enabled, b)
}

pub fn danger(ui: &mut Ui, text: &str, enabled: bool) -> egui::Response {
    let b = egui::Button::new(RichText::new(text).color(Color32::WHITE).strong().size(15.0))
        .fill(if enabled { Color32::from_rgb(185, 28, 28) } else { BORDER })
        .min_size(egui::vec2(130.0, 36.0));
    ui.add_enabled(enabled, b)
}

pub fn secondary(ui: &mut Ui, text: &str, enabled: bool) -> egui::Response {
    ui.add_enabled(enabled, egui::Button::new(RichText::new(text).size(14.5)).min_size(egui::vec2(0.0, 36.0)))
}

/// Small coloured tag.
pub fn badge(ui: &mut Ui, text: &str, color: Color32) {
    egui::Frame::new()
        .fill(color.gamma_multiply(0.18))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(Margin::symmetric(6, 1))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(11.5).color(color));
        });
}

/// Horizontal fill bar.
pub fn bar(ui: &mut Ui, frac: f32, width: f32, height: f32, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::hover());
    let p = ui.painter();
    let r = CornerRadius::same((height / 2.0) as u8);
    p.rect_filled(rect, r, Color32::from_rgb(40, 46, 55));
    let mut fill = rect;
    fill.set_width((width * frac.clamp(0.0, 1.0)).max(if frac > 0.0 { 2.0 } else { 0.0 }));
    p.rect_filled(fill, r, color);
}

pub fn page_header(ui: &mut Ui, title: &str, subtitle: &str) {
    ui.add_space(4.0);
    ui.label(RichText::new(title).heading().strong());
    ui.label(RichText::new(subtitle).color(MUTED));
    ui.add_space(10.0);
}
