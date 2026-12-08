//! Main window: top bar, sidebar navigation and the active page.

use crate::i18n::{t, Lang};
use crate::pages::{analyzer::AnalyzerPage, dupes::DupesPage, junk::JunkPage, settings, uninstall::UninstallPage};
use crate::theme::{self, ACCENT, MUTED, SIDEBAR};
use egui::{self, Color32, RichText};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use featherdisk_core::rules::Group;

#[derive(Serialize, Deserialize, Clone)]
#[serde(default)]
pub struct Settings {
    pub lang: Lang,
    /// User files (large files, duplicates) go to the Recycle Bin.
    pub recycle: bool,
    pub junk_selection: HashMap<String, bool>,
    pub dupe_roots: Vec<PathBuf>,
    pub dupe_min_idx: usize,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            lang: Lang::detect(),
            recycle: true,
            junk_selection: HashMap::new(),
            dupe_roots: std::env::var_os("USERPROFILE").map(PathBuf::from).into_iter().collect(),
            dupe_min_idx: 2,
        }
    }
}

pub struct Toast {
    pub text: String,
    pub error: bool,
    pub at: Instant,
}

/// State every page can use.
pub struct Shared {
    pub s: Settings,
    pub elevated: bool,
    pub toast: Option<Toast>,
}

impl Shared {
    pub fn t(&self, key: &str) -> &'static str {
        t(self.s.lang, key)
    }
    pub fn notify(&mut self, text: impl Into<String>, error: bool) {
        self.toast = Some(Toast { text: text.into(), error, at: Instant::now() });
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Cleanup,
    Browser,
    Analyzer,
    Dupes,
    Uninstall,
    Settings,
}

pub struct FeatherDiskApp {
    sh: Shared,
    page: Page,
    logo: egui::TextureHandle,
    cleanup: JunkPage,
    browser: JunkPage,
    analyzer: AnalyzerPage,
    dupes: DupesPage,
    uninstall: UninstallPage,
}

fn settings_path() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|a| PathBuf::from(a).join("FeatherDisk").join("settings.json"))
}

fn load_settings() -> Settings {
    let legacy = std::env::var_os("APPDATA")
        .map(|a| PathBuf::from(a).join("TurboDiskCleaner").join("settings.json"));
    settings_path()
        .filter(|p| p.exists())
        .or(legacy)
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

impl FeatherDiskApp {
    pub fn new(ctx: &egui::Context) -> Self {
        crate::fonts::install(ctx);
        theme::apply(ctx);
        let s = load_settings();
        let logo = ctx.load_texture(
            "logo",
            egui::ColorImage::from_rgba_unmultiplied([64, 64], &crate::icon::render(64)),
            egui::TextureOptions::LINEAR,
        );
        FeatherDiskApp {
            sh: Shared { s, elevated: featherdisk_core::admin::is_elevated(), toast: None },
            page: Page::Cleanup,
            logo,
            cleanup: JunkPage::new(&[Group::System, Group::Apps]),
            browser: JunkPage::new(&[Group::Browser]),
            analyzer: AnalyzerPage::new(),
            dupes: DupesPage::default(),
            uninstall: UninstallPage::default(),
        }
    }

    pub fn save_settings(&self) {
        if let Some(p) = settings_path() {
            if let Some(parent) = p.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Ok(json) = serde_json::to_string_pretty(&self.sh.s) {
                let _ = std::fs::write(p, json);
            }
        }
    }

    fn busy(&self) -> bool {
        self.cleanup.busy() || self.browser.busy() || self.analyzer.busy() || self.dupes.busy() || self.uninstall.busy()
    }

    fn top_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("top")
            .frame(egui::Frame::new().fill(SIDEBAR).inner_margin(egui::Margin::symmetric(14, 8)))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.add(egui::Image::new((self.logo.id(), egui::vec2(26.0, 26.0))));
                    ui.label(RichText::new("FeatherDisk").size(17.0).strong());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let lang_label = match self.sh.s.lang {
                            Lang::Zh => "English",
                            Lang::En => "中文",
                        };
                        if ui.button(lang_label).clicked() {
                            self.sh.s.lang = self.sh.s.lang.other();
                        }
                        ui.add_space(6.0);
                        if self.sh.elevated {
                            theme::badge(ui, self.sh.t("admin.on"), theme::OK);
                        } else {
                            if ui
                                .button(self.sh.t("admin.restart"))
                                .on_hover_text(self.sh.t("admin.restart.tip"))
                                .clicked()
                            {
                                if featherdisk_core::admin::relaunch_elevated() {
                                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                                } else {
                                    let msg = self.sh.t("admin.failed");
                                    self.sh.notify(msg, true);
                                }
                            }
                            theme::badge(ui, self.sh.t("admin.off"), MUTED);
                        }
                    });
                });
            });
    }

    fn sidebar(&mut self, ctx: &egui::Context) {
        egui::SidePanel::left("nav")
            .resizable(false)
            .exact_width(200.0)
            .frame(egui::Frame::new().fill(SIDEBAR).inner_margin(egui::Margin::symmetric(10, 14)))
            .show(ctx, |ui| {
                let items = [
                    (Page::Cleanup, "🗑", "nav.cleanup", self.cleanup.busy()),
                    (Page::Browser, "🌐", "nav.browser", self.browser.busy()),
                    (Page::Analyzer, "📊", "nav.analyzer", self.analyzer.busy()),
                    (Page::Dupes, "📋", "nav.dupes", self.dupes.busy()),
                    (Page::Uninstall, "📦", "nav.uninstall", self.uninstall.busy()),
                    (Page::Settings, "⚙", "nav.settings", false),
                ];
                for (page, icon, key, busy) in items {
                    let selected = self.page == page;
                    let text = RichText::new(format!("{icon}   {}", self.sh.t(key)))
                        .size(15.0)
                        .color(if selected { Color32::WHITE } else { theme::TEXT });
                    let fill = if selected { theme::ACCENT_DIM } else { Color32::TRANSPARENT };
                    let r = ui.add_sized(
                        [ui.available_width(), 40.0],
                        egui::Button::new(text).fill(fill).stroke(egui::Stroke::NONE),
                    );
                    if busy {
                        let c = r.rect.right_center() - egui::vec2(14.0, 0.0);
                        ui.painter().circle_filled(c, 4.0, ACCENT);
                    }
                    if r.clicked() {
                        self.page = page;
                    }
                    ui.add_space(2.0);
                }
                ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
                    ui.label(RichText::new(format!("v{}", env!("CARGO_PKG_VERSION"))).small().color(MUTED));
                });
            });
    }

    fn toast(&mut self, ctx: &egui::Context) {
        let Some(toast) = &self.sh.toast else { return };
        if toast.at.elapsed() > Duration::from_secs(5) {
            self.sh.toast = None;
            return;
        }
        let color = if toast.error { theme::DANGER } else { theme::OK };
        egui::Area::new(egui::Id::new("toast"))
            .anchor(egui::Align2::RIGHT_BOTTOM, [-20.0, -20.0])
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(theme::CARD)
                    .stroke(egui::Stroke::new(1.0_f32,color))
                    .corner_radius(8)
                    .inner_margin(egui::Margin::symmetric(14, 10))
                    .show(ui, |ui| {
                        ui.set_max_width(420.0);
                        ui.label(RichText::new(&toast.text).color(theme::TEXT));
                    });
            });
        ctx.request_repaint_after(Duration::from_millis(250));
    }

    pub fn update(&mut self, ctx: &egui::Context) {
        self.cleanup.poll(&mut self.sh);
        self.browser.poll(&mut self.sh);
        self.analyzer.poll(&mut self.sh);
        self.dupes.poll(&mut self.sh);
        self.uninstall.poll(&mut self.sh);

        self.top_bar(ctx);
        self.sidebar(ctx);
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(theme::BG).inner_margin(egui::Margin::symmetric(22, 16)))
            .show(ctx, |ui| match self.page {
                Page::Cleanup => self.cleanup.ui(ui, &mut self.sh),
                Page::Browser => self.browser.ui(ui, &mut self.sh),
                Page::Analyzer => self.analyzer.ui(ui, &mut self.sh),
                Page::Dupes => self.dupes.ui(ui, &mut self.sh),
                Page::Uninstall => self.uninstall.ui(ui, &mut self.sh),
                Page::Settings => settings::ui(ui, &mut self.sh),
            });
        self.toast(ctx);
        if self.busy() {
            ctx.request_repaint_after(Duration::from_millis(80));
        }
    }
}
