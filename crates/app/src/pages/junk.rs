//! "One-click cleanup" and "Browser" pages: pick categories, scan, clean.

use super::{confirm_dialog, progress_row};
use crate::app::Shared;
use crate::task::Task;
use crate::theme::{self, ACCENT, MUTED, OK, WARN};
use crate::util;
use eframe::egui::{self, RichText};
use std::collections::HashMap;
use tdc_core::drives::{self, DriveInfo};
use tdc_core::junk::{self, CategoryScan, CleanReport};
use tdc_core::rules::{self, Category, Group, Title};
use tdc_core::{browser, Progress};

type ScanOut = (Vec<Category>, Vec<CategoryScan>);

pub struct JunkPage {
    groups: Vec<Group>,
    cats: Vec<Category>,
    results: HashMap<String, CategoryScan>,
    scan: Option<Task<ScanOut>>,
    clean: Option<Task<CleanReport>>,
    confirm: bool,
    report: Option<CleanReport>,
    needs_scan: bool,
    disk: Option<DriveInfo>,
}

fn system_drive() -> Option<DriveInfo> {
    let d = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
    drives::info(d.chars().next().unwrap_or('C'))
}

impl JunkPage {
    pub fn new(groups: &[Group]) -> Self {
        JunkPage {
            groups: groups.to_vec(),
            cats: Vec::new(),
            results: HashMap::new(),
            scan: None,
            clean: None,
            confirm: false,
            report: None,
            needs_scan: true,
            disk: None,
        }
    }

    pub fn busy(&self) -> bool {
        self.scan.is_some() || self.clean.is_some()
    }

    fn is_browser(&self) -> bool {
        self.groups == [Group::Browser]
    }

    fn start_scan(&mut self, ctx: &egui::Context, elevated: bool) {
        self.needs_scan = false;
        let groups = self.groups.clone();
        self.disk = system_drive();
        self.scan = Some(Task::spawn(ctx, move |p: &Progress| {
            let cats: Vec<Category> = if groups == [Group::Browser] {
                browser::categories()
            } else {
                let mut v = rules::system_categories();
                v.extend(rules::app_categories());
                v.retain(|c| groups.contains(&c.group));
                v
            };
            let scans = junk::scan(&cats, elevated, p);
            (cats, scans)
        }));
    }

    pub fn poll(&mut self, sh: &mut Shared) {
        if let Some(r) = self.scan.as_mut().and_then(|t| t.poll()) {
            self.scan = None;
            match r {
                Ok((cats, scans)) => {
                    self.cats = cats;
                    self.results = scans.into_iter().map(|s| (s.id.clone(), s)).collect();
                }
                Err(_) => {
                    let m = sh.t("err.crash");
                    sh.notify(m, true);
                }
            }
        }
        if let Some(r) = self.clean.as_mut().and_then(|t| t.poll()) {
            self.clean = None;
            match r {
                Ok(rep) => {
                    let msg = sh.t("junk.done").replace("{size}", &util::size(rep.freed));
                    sh.notify(msg, false);
                    self.report = Some(rep);
                }
                Err(_) => {
                    let m = sh.t("err.crash");
                    sh.notify(m, true);
                }
            }
            self.needs_scan = true;
        }
    }

    fn locked(cat: &Category, sh: &Shared) -> bool {
        cat.admin_only() && !sh.elevated
    }

    fn is_selected(cat: &Category, sh: &Shared) -> bool {
        !Self::locked(cat, sh) && sh.s.junk_selection.get(&cat.id).copied().unwrap_or(cat.default_on)
    }

    fn selected_scans(&self, sh: &Shared) -> Vec<&CategoryScan> {
        self.cats
            .iter()
            .filter(|c| Self::is_selected(c, sh))
            .filter_map(|c| self.results.get(&c.id))
            .collect()
    }

    fn title(cat: &Category, sh: &Shared) -> String {
        match &cat.title {
            Title::Key(k) => sh.t(k).to_string(),
            Title::Text(s) => s.clone(),
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, sh: &mut Shared) {
        if self.needs_scan && !self.busy() {
            self.start_scan(ui.ctx(), sh.elevated);
        }
        let browser_page = self.is_browser();
        if browser_page {
            theme::page_header(ui, sh.t("browser.title"), sh.t("browser.subtitle"));
        } else {
            theme::page_header(ui, sh.t("cleanup.title"), sh.t("cleanup.subtitle"));
        }

        egui::TopBottomPanel::bottom(egui::Id::new(("junk_actions", browser_page)))
            .frame(egui::Frame::new().inner_margin(egui::Margin { left: 0, right: 0, top: 10, bottom: 0 }))
            .show_separator_line(false)
            .show_inside(ui, |ui| self.action_bar(ui, sh));

        egui::CentralPanel::default().frame(egui::Frame::new()).show_inside(ui, |ui| {
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                if !browser_page {
                    if let Some(d) = &self.disk {
                        disk_card(ui, sh, d);
                        ui.add_space(8.0);
                    }
                } else {
                    self.browser_notice(ui, sh);
                }
                if let Some(rep) = &self.report {
                    report_card(ui, sh, rep);
                    ui.add_space(8.0);
                }
                self.category_list(ui, sh);
            });
        });

        if self.confirm {
            let scans = self.selected_scans(sh);
            let files: u64 = scans.iter().map(|s| s.total_items()).sum();
            let bytes: u64 = scans.iter().map(|s| s.total_bytes()).sum();
            let body = sh.t("junk.confirm").replace("{n}", &util::num(files)).replace("{size}", &util::size(bytes));
            match confirm_dialog(ui.ctx(), sh, sh.t("junk.confirm.title"), &body, sh.t("btn.clean"), true) {
                Some(true) => {
                    let owned: Vec<CategoryScan> = self.selected_scans(sh).into_iter().cloned().collect();
                    self.confirm = false;
                    self.report = None;
                    self.clean = Some(Task::spawn(ui.ctx(), move |p| junk::clean(&owned, p)));
                }
                Some(false) => self.confirm = false,
                None => {}
            }
        }
    }

    fn browser_notice(&self, ui: &mut egui::Ui, sh: &Shared) {
        theme::card(ui, |ui| {
            ui.label(RichText::new(sh.t("browser.safe")).color(OK));
            let running: Vec<String> =
                self.cats.iter().filter(|c| c.running).map(|c| Self::title(c, sh)).collect();
            if !running.is_empty() {
                ui.add_space(4.0);
                ui.label(RichText::new(sh.t("browser.running").replace("{list}", &running.join("、"))).color(WARN));
            }
        });
        ui.add_space(8.0);
    }

    fn category_list(&mut self, ui: &mut egui::Ui, sh: &mut Shared) {
        let scanning = self.scan.is_some();
        if self.cats.is_empty() {
            theme::card(ui, |ui| {
                if scanning {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(sh.t("junk.detecting"));
                    });
                } else {
                    ui.label(RichText::new(sh.t(if self.is_browser() { "browser.none" } else { "junk.none" })).color(MUTED));
                }
            });
            return;
        }
        let groups = self.groups.clone();
        for g in groups {
            let cats: Vec<usize> = (0..self.cats.len()).filter(|&i| self.cats[i].group == g).collect();
            if cats.is_empty() {
                continue;
            }
            ui.horizontal(|ui| {
                let key = match g {
                    Group::System => "group.system",
                    Group::Apps => "group.apps",
                    Group::Browser => "group.browser",
                };
                ui.label(RichText::new(sh.t(key)).strong().color(MUTED));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let enabled = !self.busy();
                    if ui.add_enabled(enabled, egui::Button::new(sh.t("btn.none")).small()).clicked() {
                        for &i in &cats {
                            sh.s.junk_selection.insert(self.cats[i].id.clone(), false);
                        }
                    }
                    if ui.add_enabled(enabled, egui::Button::new(sh.t("btn.all")).small()).clicked() {
                        for &i in &cats {
                            sh.s.junk_selection.insert(self.cats[i].id.clone(), true);
                        }
                    }
                });
            });
            for i in cats {
                self.category_row(ui, sh, i, scanning);
            }
            ui.add_space(10.0);
        }
    }

    fn category_row(&self, ui: &mut egui::Ui, sh: &mut Shared, i: usize, scanning: bool) {
        let cat = &self.cats[i];
        let locked = Self::locked(cat, sh);
        let mut on = Self::is_selected(cat, sh);
        egui::Frame::new()
            .fill(theme::CARD)
            .stroke(egui::Stroke::new(1.0_f32,if on { theme::ACCENT_DIM } else { theme::BORDER }))
            .corner_radius(8)
            .inner_margin(egui::Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    if ui.add_enabled(!locked && !self.busy(), egui::Checkbox::without_text(&mut on)).changed() {
                        sh.s.junk_selection.insert(cat.id.clone(), on);
                    }
                    ui.vertical(|ui| {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(Self::title(cat, sh)).strong());
                            if locked {
                                theme::badge(ui, sh.t("badge.admin"), WARN);
                            } else if cat.some_admin() && !sh.elevated {
                                theme::badge(ui, sh.t("badge.partial_admin"), MUTED);
                            }
                            if cat.running {
                                theme::badge(ui, sh.t("badge.running"), WARN);
                            }
                        });
                        ui.label(RichText::new(sh.t(cat.desc_key)).small().color(MUTED));
                        if let Some(note) = &cat.note {
                            ui.label(RichText::new(note).small().color(MUTED));
                        }
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if scanning {
                            ui.spinner();
                        } else if let Some(r) = self.results.get(&cat.id) {
                            let bytes = r.total_bytes();
                            let color = if bytes > 0 && on { ACCENT } else { MUTED };
                            ui.vertical(|ui| {
                                ui.with_layout(egui::Layout::top_down(egui::Align::Max), |ui| {
                                    ui.label(RichText::new(util::size(bytes)).strong().size(15.0).color(color));
                                    let items = sh.t("junk.items").replace("{n}", &util::num(r.total_items()));
                                    ui.label(RichText::new(items).small().color(MUTED));
                                });
                            });
                        } else {
                            ui.label(RichText::new("—").color(MUTED));
                        }
                    });
                });
            });
        ui.add_space(4.0);
    }

    fn action_bar(&mut self, ui: &mut egui::Ui, sh: &mut Shared) {
        theme::card(ui, |ui| {
            if let Some(task) = &self.scan {
                let p = &task.progress;
                let text = sh
                    .t("junk.scanning")
                    .replace("{n}", &util::num(p.items()))
                    .replace("{size}", &util::size(p.bytes()));
                if progress_row(ui, sh, None, &text) {
                    p.cancel();
                }
                return;
            }
            if let Some(task) = &self.clean {
                let text = sh.t("junk.cleaning").to_string();
                if progress_row(ui, sh, task.progress.fraction(), &text) {
                    task.progress.cancel();
                }
                return;
            }
            let scans = self.selected_scans(sh);
            let bytes: u64 = scans.iter().map(|s| s.total_bytes()).sum();
            let count = self.cats.iter().filter(|c| Self::is_selected(c, sh)).count();
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(RichText::new(sh.t("junk.can_free")).small().color(MUTED));
                    ui.label(RichText::new(util::size(bytes)).size(24.0).strong().color(ACCENT));
                });
                ui.add_space(10.0);
                ui.label(RichText::new(sh.t("junk.selected").replace("{n}", &count.to_string())).color(MUTED));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if theme::primary(ui, sh.t("btn.clean_now"), bytes > 0).clicked() {
                        self.confirm = true;
                    }
                    if theme::secondary(ui, sh.t("btn.rescan"), true).clicked() {
                        self.report = None;
                        self.start_scan(ui.ctx(), sh.elevated);
                    }
                });
            });
        });
    }
}

fn disk_card(ui: &mut egui::Ui, sh: &Shared, d: &DriveInfo) {
    theme::card(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("🖴  {}", d.root())).strong().size(16.0));
            ui.label(RichText::new(&d.label).color(MUTED));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let free = sh.t("disk.free").replace("{size}", &util::size(d.free));
                ui.label(RichText::new(free).strong());
            });
        });
        let frac = if d.total > 0 { d.used() as f32 / d.total as f32 } else { 0.0 };
        let color = if frac > 0.9 { theme::DANGER } else if frac > 0.75 { WARN } else { ACCENT };
        theme::bar(ui, frac, ui.available_width(), 10.0, color);
        let used = sh.t("disk.used").replace("{used}", &util::size(d.used())).replace("{total}", &util::size(d.total));
        ui.label(RichText::new(used).small().color(MUTED));
    });
}

fn report_card(ui: &mut egui::Ui, sh: &Shared, rep: &CleanReport) {
    theme::card(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(RichText::new("✔").size(22.0).color(OK));
            ui.vertical(|ui| {
                let head = sh.t("junk.report").replace("{size}", &util::size(rep.freed)).replace("{n}", &util::num(rep.deleted));
                ui.label(RichText::new(head).strong());
                if rep.failed > 0 {
                    let skipped = sh.t("junk.report.skipped").replace("{n}", &util::num(rep.failed));
                    ui.label(RichText::new(skipped).small().color(MUTED));
                }
            });
        });
    });
}
