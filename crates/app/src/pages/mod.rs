pub mod analyzer;
pub mod dupes;
pub mod junk;
pub mod settings;
pub mod uninstall;

use crate::app::Shared;
use crate::theme;
use eframe::egui::{self, RichText};

/// Centered confirmation dialog. Returns Some(true) on confirm, Some(false) on cancel.
pub fn confirm_dialog(ctx: &egui::Context, sh: &Shared, title: &str, body: &str, ok: &str, danger: bool) -> Option<bool> {
    let mut result = None;
    egui::Window::new(RichText::new(title).strong())
        .id(egui::Id::new("confirm"))
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
        .fixed_size([420.0, 0.0])
        .show(ctx, |ui| {
            ui.add_space(4.0);
            ui.label(body);
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                let ok_btn = if danger { theme::danger(ui, ok, true) } else { theme::primary(ui, ok, true) };
                if ok_btn.clicked() {
                    result = Some(true);
                }
                if theme::secondary(ui, sh.t("btn.cancel"), true).clicked() {
                    result = Some(false);
                }
            });
        });
    if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        result = Some(false);
    }
    result
}

/// Progress bar with a cancel button. Returns true when cancel was clicked.
pub fn progress_row(ui: &mut egui::Ui, sh: &Shared, frac: Option<f32>, text: &str) -> bool {
    let mut cancel = false;
    ui.horizontal(|ui| {
        let w = (ui.available_width() - 110.0).max(100.0);
        let bar = match frac {
            Some(f) => egui::ProgressBar::new(f).show_percentage(),
            None => egui::ProgressBar::new(0.0).animate(true),
        };
        ui.add_sized([w, 22.0], bar.text(text).fill(theme::ACCENT_DIM));
        if theme::secondary(ui, sh.t("btn.cancel"), true).clicked() {
            cancel = true;
        }
    });
    cancel
}
