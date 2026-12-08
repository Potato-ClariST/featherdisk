//! "One-click cleanup" and "Browser" pages: pick categories, scan, clean.
//! The cleanup page also lists installers, archives and disk images found on
//! every drive; those are reviewed by the user and go to the Recycle Bin.

use super::{confirm_dialog, progress_row};
use crate::app::Shared;
use crate::task::Task;
use crate::theme::{self, ACCENT, MUTED, OK, WARN};
use crate::util;
use egui::{self, Align, Layout, RichText};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use featherdisk_core::delete::{self, UserDeleteMode};
use featherdisk_core::drives::{self, DriveInfo};
use featherdisk_core::junk::{self, CategoryScan, CleanReport};
use featherdisk_core::leftovers::{self, Kind, Leftover};
use featherdisk_core::rules::{self, Category, Group, Title};
use featherdisk_core::{browser, Progress};

type ScanOut = (Vec<Category>, Vec<CategoryScan>);

pub struct JunkPage {
    groups: Vec<Group>,
    cats: Vec<Category>,
    results: HashMap<String, Arc<CategoryScan>>,
    scan: Option<Task<ScanOut>>,
    clean: Option<Task<CleanReport>>,
    confirm: bool,
    report: Option<CleanReport>,
    needs_scan: bool,
    disks: Vec<DriveInfo>,
    /// Installers / archives / disk images on every drive (cleanup page only).
    with_leftovers: bool,
    lo_scan: Option<Task<Vec<Leftover>>>,
    lo_files: Vec<Leftover>,
    lo_scanned: bool,
    /// Files the user unticked in the review window.
    lo_excluded: HashSet<PathBuf>,
    /// Every file shown so far, so OneDrive files are unticked only the first
    /// time they appear (a later tick by the user sticks across rescans).
    lo_seen: HashSet<PathBuf>,
    review: Option<Kind>,
}

fn kind_id(k: Kind) -> &'static str {
    match k {
        Kind::Installer => "leftover:installer",
        Kind::Archive => "leftover:archive",
        Kind::DiskImage => "leftover:disk_image",
    }
}

fn kind_keys(k: Kind) -> (&'static str, &'static str) {
    match k {
        Kind::Installer => ("lo.installer", "lo.installer.desc"),
        Kind::Archive => ("lo.archive", "lo.archive.desc"),
        Kind::DiskImage => ("lo.disk_image", "lo.disk_image.desc"),
    }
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
            disks: Vec::new(),
            with_leftovers: !groups.contains(&Group::Browser),
            lo_scan: None,
            lo_files: Vec::new(),
            lo_scanned: false,
            lo_excluded: HashSet::new(),
            lo_seen: HashSet::new(),
            review: None,
        }
    }

    pub fn busy(&self) -> bool {
        self.scan.is_some() || self.clean.is_some() || self.lo_scan.is_some()
    }

    fn is_browser(&self) -> bool {
        self.groups == [Group::Browser]
    }

    fn start_scan(&mut self, ctx: &egui::Context, elevated: bool) {
        self.needs_scan = false;
        let groups = self.groups.clone();
        self.disks = drives::list();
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
        if self.with_leftovers {
            self.lo_scan = Some(Task::spawn(ctx, |p| leftovers::scan(&leftovers::all_drive_roots(), p)));
        }
    }

    pub fn poll(&mut self, sh: &mut Shared) {
        if let Some(r) = self.scan.as_mut().and_then(|t| t.poll()) {
            self.scan = None;
            match r {
                Ok((cats, scans)) => {
                    self.cats = cats;
                    self.results = scans.into_iter().map(|s| (s.id.clone(), Arc::new(s))).collect();
                }
                Err(_) => {
                    let m = sh.t("err.crash");
                    sh.notify(m, true);
                }
            }
        }
        if let Some(r) = self.lo_scan.as_mut().and_then(|t| t.poll()) {
            self.lo_scan = None;
            match r {
                Ok(files) => {
                    self.lo_files = files;
                    self.lo_scanned = true;
                    let present: HashSet<&PathBuf> = self.lo_files.iter().map(|f| &f.path).collect();
                    self.lo_excluded.retain(|p| present.contains(p));
                    // Deleting a OneDrive file deletes the cloud copy too:
                    // start those unticked.
                    for f in &self.lo_files {
                        if self.lo_seen.insert(f.path.clone()) && f.onedrive {
                            self.lo_excluded.insert(f.path.clone());
                        }
                    }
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

    fn kind_selected(k: Kind, sh: &Shared) -> bool {
        sh.s.junk_selection.get(kind_id(k)).copied().unwrap_or(false)
    }

    fn selected_scans(&self, sh: &Shared) -> Vec<&CategoryScan> {
        self.cats
            .iter()
            .filter(|c| Self::is_selected(c, sh))
            .filter_map(|c| self.results.get(&c.id).map(Arc::as_ref))
            .collect()
    }

    /// Leftover files that will be deleted: selected kinds minus unticked files.
    fn selected_leftovers(&self, sh: &Shared) -> Vec<&Leftover> {
        self.lo_files
            .iter()
            .filter(|f| Self::kind_selected(f.kind, sh) && !self.lo_excluded.contains(&f.path))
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
                    disks_card(ui, sh, &self.disks);
                    ui.add_space(8.0);
                } else {
                    self.browser_notice(ui, sh);
                }
                if let Some(rep) = &self.report {
                    report_card(ui, sh, rep);
                    ui.add_space(8.0);
                }
                self.category_list(ui, sh);
                if self.with_leftovers {
                    self.leftover_section(ui, sh);
                }
            });
        });

        self.review_window(ui.ctx(), sh);
        self.confirm_clean(ui.ctx(), sh);
    }

    fn confirm_clean(&mut self, ctx: &egui::Context, sh: &mut Shared) {
        if !self.confirm {
            return;
        }
        let scans = self.selected_scans(sh);
        let files: u64 = scans.iter().map(|s| s.total_items()).sum();
        let bytes: u64 = scans.iter().map(|s| s.total_bytes()).sum();
        let lo = self.selected_leftovers(sh);
        let lo_bytes: u64 = lo.iter().map(|f| f.size).sum();
        let mode = if sh.s.recycle { UserDeleteMode::RecycleBin } else { UserDeleteMode::Permanent };
        let mut body = String::new();
        if files > 0 {
            body += &sh.t("junk.confirm").replace("{n}", &util::num(files)).replace("{size}", &util::size(bytes));
        }
        if !lo.is_empty() {
            if !body.is_empty() {
                body += "\n\n";
            }
            let key = if mode == UserDeleteMode::RecycleBin { "lo.confirm.recycle" } else { "lo.confirm.permanent" };
            body += &sh.t(key).replace("{n}", &util::num(lo.len() as u64)).replace("{size}", &util::size(lo_bytes));
        }
        match confirm_dialog(ctx, sh, sh.t("junk.confirm.title"), &body, sh.t("btn.clean"), true) {
            Some(true) => {
                let owned: Vec<Arc<CategoryScan>> = self
                    .cats
                    .iter()
                    .filter(|c| Self::is_selected(c, sh))
                    .filter_map(|c| self.results.get(&c.id).cloned())
                    .collect();
                let lo: Vec<(PathBuf, u64)> = self.selected_leftovers(sh).iter().map(|f| (f.path.clone(), f.size)).collect();
                self.confirm = false;
                self.report = None;
                self.clean = Some(Task::spawn(ctx, move |p| {
                    let mut rep = junk::clean(&owned, p);
                    if !lo.is_empty() && !p.is_cancelled() {
                        let paths: Vec<PathBuf> = lo.iter().map(|x| x.0.clone()).collect();
                        let user = delete::delete_user_files(&paths, mode, p);
                        let done: HashSet<&PathBuf> = user.deleted.iter().collect();
                        rep.freed += lo.iter().filter(|x| done.contains(&x.0)).map(|x| x.1).sum::<u64>();
                        rep.deleted += user.deleted.len() as u64;
                        rep.failed += user.failed.len() as u64;
                    }
                    rep
                }));
            }
            Some(false) => self.confirm = false,
            None => {}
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
            let ids: Vec<String> = cats.iter().map(|&i| self.cats[i].id.clone()).collect();
            let key = match g {
                Group::System => "group.system",
                Group::Apps => "group.apps",
                Group::Browser => "group.browser",
            };
            group_header(ui, sh, sh.t(key), None, &ids, !self.busy());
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
        let title = Self::title(cat, sh);
        let stats = if scanning {
            None
        } else {
            self.results.get(&cat.id).map(|r| (r.total_bytes(), r.total_items()))
        };
        let resp = row_card(ui, sh, &mut on, !locked && !self.busy(), &title, sh.t(cat.desc_key), cat.note.as_deref(), stats, scanning, |ui| {
            if locked {
                theme::badge(ui, sh.t("badge.admin"), WARN);
            } else if cat.some_admin() && !sh.elevated {
                theme::badge(ui, sh.t("badge.partial_admin"), MUTED);
            }
            if cat.running {
                theme::badge(ui, sh.t("badge.running"), WARN);
            }
        });
        if resp.toggled {
            sh.s.junk_selection.insert(cat.id.clone(), on);
        }
    }

    fn leftover_section(&mut self, ui: &mut egui::Ui, sh: &mut Shared) {
        let ids: Vec<String> = Kind::ALL.iter().map(|k| kind_id(*k).to_string()).collect();
        let note = sh.t("lo.note");
        group_header(ui, sh, sh.t("group.leftovers"), Some(note), &ids, !self.busy());
        let scanning = self.lo_scan.is_some();
        for kind in Kind::ALL {
            let mut on = Self::kind_selected(kind, sh);
            let files: Vec<&Leftover> = self.lo_files.iter().filter(|f| f.kind == kind).collect();
            let kept: Vec<&&Leftover> = files.iter().filter(|f| !self.lo_excluded.contains(&f.path)).collect();
            let stats = (self.lo_scanned && !scanning).then(|| (kept.iter().map(|f| f.size).sum(), kept.len() as u64));
            let (title_key, desc_key) = kind_keys(kind);
            let unticked = files.len() - kept.len();
            let od = files.iter().filter(|f| f.onedrive).count();
            let mut notes = Vec::new();
            if unticked > 0 {
                notes.push(sh.t("lo.unticked").replace("{n}", &unticked.to_string()));
            }
            if od > 0 {
                notes.push(sh.t("lo.onedrive_note").replace("{n}", &od.to_string()));
            }
            let note = (!notes.is_empty()).then(|| notes.join(" · "));
            let mut open_review = false;
            let resp = row_card(ui, sh, &mut on, !self.busy(), sh.t(title_key), sh.t(desc_key), note.as_deref(), stats, scanning, |ui| {
                if !files.is_empty() && ui.small_button(sh.t("lo.review")).clicked() {
                    open_review = true;
                }
            });
            if resp.toggled {
                sh.s.junk_selection.insert(kind_id(kind).to_string(), on);
            }
            if open_review {
                self.review = Some(kind);
            }
        }
        if let Some(task) = &self.lo_scan {
            let p = &task.progress;
            let text = sh.t("lo.scanning").replace("{n}", &util::num(p.items()));
            ui.label(RichText::new(text).small().color(MUTED));
            ui.label(RichText::new(p.message()).small().color(MUTED));
        }
    }

    fn review_window(&mut self, ctx: &egui::Context, sh: &Shared) {
        let Some(kind) = self.review else { return };
        let mut open = true;
        let (title_key, _) = kind_keys(kind);
        let files: Vec<&Leftover> = self.lo_files.iter().filter(|f| f.kind == kind).collect();
        let excluded = &mut self.lo_excluded;
        egui::Window::new(RichText::new(sh.t(title_key)).strong())
            .id(egui::Id::new("lo_review"))
            .open(&mut open)
            .collapsible(false)
            .default_size([780.0, 480.0])
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                let kept: u64 = files.iter().filter(|f| !excluded.contains(&f.path)).map(|f| f.size).sum();
                let kept_n = files.iter().filter(|f| !excluded.contains(&f.path)).count();
                ui.horizontal(|ui| {
                    let line = sh
                        .t("lo.review.summary")
                        .replace("{n}", &util::num(kept_n as u64))
                        .replace("{total}", &util::num(files.len() as u64))
                        .replace("{size}", &util::size(kept));
                    ui.label(RichText::new(line).strong());
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button(sh.t("btn.none")).clicked() {
                            excluded.extend(files.iter().map(|f| f.path.clone()));
                        }
                        if ui.button(sh.t("btn.all")).clicked() {
                            for f in &files {
                                excluded.remove(&f.path);
                            }
                        }
                    });
                });
                ui.separator();
                let row_h = 24.0;
                egui::ScrollArea::vertical().auto_shrink([false, false]).show_rows(ui, row_h, files.len(), |ui, range| {
                    for f in &files[range] {
                        ui.horizontal(|ui| {
                            let mut on = !excluded.contains(&f.path);
                            if ui.add(egui::Checkbox::without_text(&mut on)).changed() {
                                if on {
                                    excluded.remove(&f.path);
                                } else {
                                    excluded.insert(f.path.clone());
                                }
                            }
                            let w = (ui.available_width() - 210.0).max(120.0);
                            ui.allocate_ui_with_layout(egui::vec2(w, row_h), Layout::left_to_right(Align::Center), |ui| {
                                ui.set_min_width(w);
                                if f.onedrive {
                                    theme::badge(ui, "☁ OneDrive", theme::WARN);
                                }
                                ui.add(egui::Label::new(f.path.display().to_string()).truncate())
                                    .on_hover_text(if f.onedrive { sh.t("lo.onedrive_tip") } else { "" });
                            });
                            ui.add_sized([76.0, row_h], egui::Label::new(RichText::new(util::size(f.size)).strong()));
                            ui.label(RichText::new(util::date(f.modified)).small().color(MUTED));
                            if ui.small_button("📂").on_hover_text(sh.t("ctx.reveal")).clicked() {
                                util::reveal(&f.path);
                            }
                        });
                    }
                });
            });
        if !open {
            self.review = None;
        }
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
            if let Some(task) = &self.lo_scan {
                let p = &task.progress;
                let text = sh.t("lo.scanning").replace("{n}", &util::num(p.items()));
                if progress_row(ui, sh, None, &text) {
                    p.cancel();
                }
                return;
            }
            let bytes: u64 = self.selected_scans(sh).iter().map(|s| s.total_bytes()).sum::<u64>()
                + self.selected_leftovers(sh).iter().map(|f| f.size).sum::<u64>();
            let count = self.cats.iter().filter(|c| Self::is_selected(c, sh)).count()
                + if self.with_leftovers { Kind::ALL.iter().filter(|k| Self::kind_selected(**k, sh)).count() } else { 0 };
            let busy = self.busy();
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(RichText::new(sh.t("junk.can_free")).small().color(MUTED));
                    ui.label(RichText::new(util::size(bytes)).size(24.0).strong().color(ACCENT));
                });
                ui.add_space(10.0);
                ui.label(RichText::new(sh.t("junk.selected").replace("{n}", &count.to_string())).color(MUTED));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if theme::primary(ui, sh.t("btn.clean_now"), bytes > 0 && !busy).clicked() {
                        self.confirm = true;
                    }
                    if theme::secondary(ui, sh.t("btn.rescan"), !busy).clicked() {
                        self.report = None;
                        self.start_scan(ui.ctx(), sh.elevated);
                    }
                });
            });
        });
    }
}

struct RowResponse {
    toggled: bool,
}

/// One selectable category card: checkbox, title + badges, description, size.
#[allow(clippy::too_many_arguments)]
fn row_card(
    ui: &mut egui::Ui,
    sh: &Shared,
    on: &mut bool,
    enabled: bool,
    title: &str,
    desc: &str,
    note: Option<&str>,
    stats: Option<(u64, u64)>,
    scanning: bool,
    extra: impl FnOnce(&mut egui::Ui),
) -> RowResponse {
    let mut toggled = false;
    egui::Frame::new()
        .fill(theme::CARD)
        .stroke(egui::Stroke::new(1.0_f32, if *on { theme::ACCENT_DIM } else { theme::BORDER }))
        .corner_radius(8)
        .inner_margin(egui::Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                if ui.add_enabled(enabled, egui::Checkbox::without_text(on)).changed() {
                    toggled = true;
                }
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(title).strong());
                        extra(ui);
                    });
                    ui.label(RichText::new(desc).small().color(MUTED));
                    if let Some(note) = note {
                        ui.label(RichText::new(note).small().color(MUTED));
                    }
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if scanning {
                        ui.spinner();
                    } else if let Some((bytes, items)) = stats {
                        let color = if bytes > 0 && *on { ACCENT } else { MUTED };
                        ui.with_layout(Layout::top_down(Align::Max), |ui| {
                            ui.label(RichText::new(util::size(bytes)).strong().size(15.0).color(color));
                            let items = sh.t("junk.items").replace("{n}", &util::num(items));
                            ui.label(RichText::new(items).small().color(MUTED));
                        });
                    } else {
                        ui.label(RichText::new("—").color(MUTED));
                    }
                });
            });
        });
    ui.add_space(4.0);
    RowResponse { toggled }
}

/// Group title with All / None buttons.
fn group_header(ui: &mut egui::Ui, sh: &mut Shared, title: &str, note: Option<&str>, ids: &[String], enabled: bool) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(title).strong().color(MUTED));
        if let Some(n) = note {
            ui.label(RichText::new(n).small().color(MUTED));
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui.add_enabled(enabled, egui::Button::new(sh.t("btn.none")).small()).clicked() {
                for id in ids {
                    sh.s.junk_selection.insert(id.clone(), false);
                }
            }
            if ui.add_enabled(enabled, egui::Button::new(sh.t("btn.all")).small()).clicked() {
                for id in ids {
                    sh.s.junk_selection.insert(id.clone(), true);
                }
            }
        });
    });
}

/// Free space of every drive.
fn disks_card(ui: &mut egui::Ui, sh: &Shared, disks: &[DriveInfo]) {
    theme::card(ui, |ui| {
        for (i, d) in disks.iter().enumerate() {
            if i > 0 {
                ui.add_space(6.0);
            }
            ui.horizontal(|ui| {
                let icon = if d.removable { "🔌" } else { "🖴" };
                ui.label(RichText::new(format!("{icon}  {}", d.root())).strong().size(15.0));
                ui.label(RichText::new(&d.label).color(MUTED));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let free = sh.t("disk.free").replace("{size}", &util::size(d.free));
                    ui.label(RichText::new(free).strong());
                    let used = sh.t("disk.used").replace("{used}", &util::size(d.used())).replace("{total}", &util::size(d.total));
                    ui.label(RichText::new(used).small().color(MUTED));
                });
            });
            let frac = if d.total > 0 { d.used() as f32 / d.total as f32 } else { 0.0 };
            let color = if frac > 0.9 { theme::DANGER } else if frac > 0.75 { WARN } else { ACCENT };
            theme::bar(ui, frac, ui.available_width(), 8.0, color);
        }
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
