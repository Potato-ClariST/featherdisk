//! Settings and about.

use crate::app::Shared;
use crate::i18n::Lang;
use crate::theme::{self, MUTED, OK};
use crate::util;
use egui::{self, RichText};

pub fn ui(ui: &mut egui::Ui, sh: &mut Shared) {
    theme::page_header(ui, sh.t("settings.title"), sh.t("settings.subtitle"));
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        theme::card(ui, |ui| {
            ui.label(RichText::new(sh.t("settings.lang")).strong());
            ui.horizontal(|ui| {
                ui.radio_value(&mut sh.s.lang, Lang::Zh, "繁體中文");
                ui.radio_value(&mut sh.s.lang, Lang::En, "English");
            });
        });
        ui.add_space(8.0);
        theme::card(ui, |ui| {
            ui.label(RichText::new(sh.t("settings.delete_mode")).strong());
            let (recycle, permanent) = (sh.t("settings.recycle"), sh.t("settings.permanent"));
            ui.radio_value(&mut sh.s.recycle, true, recycle);
            ui.radio_value(&mut sh.s.recycle, false, permanent);
            ui.label(RichText::new(sh.t("settings.delete_mode.note")).small().color(MUTED));
        });
        ui.add_space(8.0);
        theme::card(ui, |ui| {
            ui.label(RichText::new(sh.t("settings.admin")).strong());
            if sh.elevated {
                ui.label(RichText::new(sh.t("settings.admin.on")).color(OK));
            } else {
                ui.label(RichText::new(sh.t("settings.admin.off")).color(MUTED));
                if ui.button(sh.t("admin.restart")).clicked() {
                    if featherdisk_core::admin::relaunch_elevated() {
                        ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                    } else {
                        let m = sh.t("admin.failed");
                        sh.notify(m, true);
                    }
                }
            }
        });
        ui.add_space(8.0);
        theme::card(ui, |ui| {
            ui.label(RichText::new(sh.t("settings.logs")).strong());
            let dir = featherdisk_core::delete::log_dir();
            ui.label(RichText::new(dir.display().to_string()).small().color(MUTED));
            if ui.button(sh.t("settings.open_logs")).clicked() {
                util::open_folder(&dir);
            }
        });
        ui.add_space(8.0);
        theme::card(ui, |ui| {
            ui.label(RichText::new(format!("FeatherDisk v{}", env!("CARGO_PKG_VERSION"))).strong());
            ui.label(RichText::new(sh.t("settings.about")).small().color(MUTED));
        });
    });
}
