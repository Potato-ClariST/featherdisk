//! Uninstaller page: installed programs (desktop + Store), normal / batch /
//! forced removal with a leftover review, and leftovers of programs that are
//! already gone.

use super::{confirm_dialog, progress_row};
use crate::app::Shared;
use crate::task::Task;
use crate::theme::{self, ACCENT, MUTED, OK, WARN};
use crate::util;
use egui::{self, Align, Layout, RichText};
use egui_extras::{Column, TableBuilder};
use std::collections::HashSet;
use std::path::PathBuf;
use featherdisk_core::orphans::{self, Orphan};
use featherdisk_core::programs::{self, Program};
use featherdisk_core::uninstall::{self, Remnant, RemnantKind, RemovalReport, RunOutcome};

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Installed,
    Orphans,
}

#[derive(Clone, Copy, PartialEq)]
enum Show {
    All,
    Desktop,
    Store,
}

#[derive(Clone, Copy, PartialEq)]
enum Sort {
    Name,
    Size,
    Date,
}

#[derive(PartialEq)]
enum Stage {
    Confirm,
    Uninstalling,
    Scanning,
    Review,
    Removing,
    Done,
}

type ScanOut = (Vec<(Program, Vec<Remnant>, bool)>, Vec<Program>);

/// One uninstall run over one or more programs.
struct Job {
    force: bool,
    programs: Vec<Program>,
    stage: Stage,
    run: Option<Task<Vec<(String, RunOutcome)>>>,
    scan: Option<Task<ScanOut>>,
    remove: Option<Task<RemovalReport>>,
    /// (program, remnants with tick, still installed)
    review: Vec<(Program, Vec<(Remnant, bool)>, bool)>,
    outcomes: Vec<(String, RunOutcome)>,
    report: Option<RemovalReport>,
}

pub struct UninstallPage {
    tab: Tab,
    programs: Vec<Program>,
    list: Option<Task<Vec<Program>>>,
    loaded: bool,
    filter: String,
    show: Show,
    sort: Sort,
    programs_gen: u64,
    cached_key: (String, Show, Sort, u64),
    cached_idx: Vec<usize>,
    selected: HashSet<String>,
    job: Option<Job>,
    orphan_scan: Option<Task<(Vec<Orphan>, Vec<Orphan>)>>,
    orphans: Vec<Orphan>,
    msi_orphans: Vec<Orphan>,
    orphans_loaded: bool,
    orphan_sel: HashSet<PathBuf>,
    orphan_confirm: bool,
    orphan_remove: Option<Task<RemovalReport>>,
}

impl Default for UninstallPage {
    fn default() -> Self {
        UninstallPage {
            tab: Tab::Installed,
            programs: Vec::new(),
            list: None,
            loaded: false,
            filter: String::new(),
            show: Show::All,
            sort: Sort::Name,
            programs_gen: 0,
            cached_key: (String::new(), Show::All, Sort::Name, u64::MAX),
            cached_idx: Vec::new(),
            selected: HashSet::new(),
            job: None,
            orphan_scan: None,
            orphans: Vec::new(),
            msi_orphans: Vec::new(),
            orphans_loaded: false,
            orphan_sel: HashSet::new(),
            orphan_confirm: false,
            orphan_remove: None,
        }
    }
}

fn kind_key(k: &RemnantKind) -> &'static str {
    match k {
        RemnantKind::Folder(_) => "rm.folder",
        RemnantKind::File(_) => "rm.file",
        RemnantKind::Shortcut(_) => "rm.shortcut",
        RemnantKind::Registry(_) => "rm.registry",
        RemnantKind::Service(_) => "rm.service",
        RemnantKind::Process { .. } => "rm.process",
    }
}

impl UninstallPage {
    pub fn busy(&self) -> bool {
        self.list.is_some()
            || self.orphan_scan.is_some()
            || self.orphan_remove.is_some()
            || self.job.as_ref().is_some_and(|j| j.run.is_some() || j.scan.is_some() || j.remove.is_some())
    }

    fn reload(&mut self, ctx: &egui::Context) {
        if self.list.is_none() {
            self.list = Some(Task::spawn(ctx, |_| programs::list_all()));
        }
    }

    fn scan_orphans(&mut self, ctx: &egui::Context, elevated: bool) {
        if self.orphan_scan.is_some() {
            return;
        }
        self.orphan_scan = Some(Task::spawn(ctx, move |p| {
            let installed = programs::list_all();
            let folders = orphans::scan_folders(&installed, p);
            let msi = if elevated { orphans::scan_installer_cache() } else { Vec::new() };
            (folders, msi)
        }));
    }

    pub fn poll(&mut self, sh: &mut Shared) {
        if let Some(r) = self.list.as_mut().and_then(|t| t.poll()) {
            self.list = None;
            match r {
                Ok(v) => {
                    let ids: HashSet<&String> = v.iter().map(|p| &p.id).collect();
                    self.selected.retain(|id| ids.contains(id));
                    self.programs = v;
                    self.programs_gen += 1;
                    self.loaded = true;
                }
                Err(_) => {
                    let m = sh.t("err.crash");
                    sh.notify(m, true);
                }
            }
        }
        if let Some(r) = self.orphan_scan.as_mut().and_then(|t| t.poll()) {
            self.orphan_scan = None;
            if let Ok((f, m)) = r {
                self.orphans = f;
                self.msi_orphans = m;
                self.orphans_loaded = true;
                let present: HashSet<&PathBuf> = self.orphans.iter().chain(&self.msi_orphans).map(|o| &o.path).collect();
                self.orphan_sel.retain(|p| present.contains(p));
            }
        }
        if let Some(r) = self.orphan_remove.as_mut().and_then(|t| t.poll()) {
            self.orphan_remove = None;
            if let Ok(rep) = r {
                notify_report(sh, &rep);
            }
            self.orphans_loaded = false;
        }
        if let Some(job) = &mut self.job {
            if let Some(r) = job.run.as_mut().and_then(|t| t.poll()) {
                job.run = None;
                job.outcomes = r.unwrap_or_default();
                job.stage = Stage::Scanning;
            }
            if let Some(r) = job.scan.as_mut().and_then(|t| t.poll()) {
                job.scan = None;
                if let Ok((found, installed)) = r {
                    job.review = found
                        .into_iter()
                        .map(|(p, rs, still)| {
                            let ticked = rs.into_iter().map(|r| {
                                let t = r.sure;
                                (r, t)
                            });
                            (p, ticked.collect(), still)
                        })
                        .collect();
                    self.programs = installed;
                    self.programs_gen += 1;
                }
                job.stage = Stage::Review;
            }
            if let Some(r) = job.remove.as_mut().and_then(|t| t.poll()) {
                job.remove = None;
                if let Ok(rep) = r {
                    notify_report(sh, &rep);
                    job.report = Some(rep);
                }
                job.stage = Stage::Done;
            }
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, sh: &mut Shared) {
        if !self.loaded && self.list.is_none() {
            self.reload(ui.ctx());
        }
        theme::page_header(ui, sh.t("un.title"), sh.t("un.subtitle"));
        if !sh.elevated {
            theme::card(ui, |ui| {
                ui.label(RichText::new(sh.t("un.admin_hint")).color(WARN));
            });
            ui.add_space(6.0);
        }
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.tab, Tab::Installed, RichText::new(sh.t("un.tab.installed")).size(15.0));
            ui.selectable_value(&mut self.tab, Tab::Orphans, RichText::new(sh.t("un.tab.orphans")).size(15.0));
        });
        ui.separator();
        match self.tab {
            Tab::Installed => self.installed_tab(ui, sh),
            Tab::Orphans => {
                if !self.orphans_loaded && self.orphan_scan.is_none() {
                    self.scan_orphans(ui.ctx(), sh.elevated);
                }
                self.orphans_tab(ui, sh);
            }
        }
        self.job_window(ui.ctx(), sh);
        self.orphan_confirm_dialog(ui.ctx(), sh);
    }

    fn ensure_visible(&mut self) {
        if self.cached_key.0 == self.filter
            && self.cached_key.1 == self.show
            && self.cached_key.2 == self.sort
            && self.cached_key.3 == self.programs_gen
        {
            return;
        }
        let needle = self.filter.to_lowercase();
        let mut idx: Vec<usize> = self
            .programs
            .iter()
            .enumerate()
            .filter(|(_, p)| match self.show {
                Show::All => true,
                Show::Desktop => !p.is_store(),
                Show::Store => p.is_store(),
            })
            .filter(|(_, p)| {
                needle.is_empty()
                    || p.name.to_lowercase().contains(&needle)
                    || p.publisher.to_lowercase().contains(&needle)
            })
            .map(|(i, _)| i)
            .collect();
        match self.sort {
            Sort::Name => {}
            Sort::Size => idx.sort_by(|&a, &b| self.programs[b].size.cmp(&self.programs[a].size)),
            Sort::Date => idx.sort_by(|&a, &b| self.programs[b].install_date.cmp(&self.programs[a].install_date)),
        }
        self.cached_idx = idx;
        self.cached_key = (self.filter.clone(), self.show, self.sort, self.programs_gen);
    }

    fn installed_tab(&mut self, ui: &mut egui::Ui, sh: &mut Shared) {
        let busy = self.busy();
        egui::TopBottomPanel::bottom("un_actions")
            .frame(egui::Frame::new().inner_margin(egui::Margin { left: 0, right: 0, top: 8, bottom: 0 }))
            .show_separator_line(false)
            .show_inside(ui, |ui| {
                theme::card(ui, |ui| {
                    ui.horizontal(|ui| {
                        let n = self.selected.len();
                        ui.label(RichText::new(sh.t("un.selected").replace("{n}", &n.to_string())).color(MUTED));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if theme::primary(ui, sh.t("un.uninstall"), n > 0 && !busy && self.job.is_none()).clicked() {
                                self.start_job(false);
                            }
                            if theme::danger(ui, sh.t("un.force"), n > 0 && !busy && self.job.is_none())
                                .on_hover_text(sh.t("un.force.tip"))
                                .clicked()
                            {
                                self.start_job(true);
                            }
                        });
                    });
                });
            });
        egui::CentralPanel::default().frame(egui::Frame::new()).show_inside(ui, |ui| {
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut self.filter).hint_text(sh.t("files.filter")).desired_width(220.0));
                ui.selectable_value(&mut self.show, Show::All, sh.t("un.show.all"));
                ui.selectable_value(&mut self.show, Show::Desktop, sh.t("un.show.desktop"));
                ui.selectable_value(&mut self.show, Show::Store, sh.t("un.show.store"));
                ui.add_space(8.0);
                egui::ComboBox::from_id_salt("un_sort")
                    .selected_text(match self.sort {
                        Sort::Name => sh.t("un.sort.name"),
                        Sort::Size => sh.t("un.sort.size"),
                        Sort::Date => sh.t("un.sort.date"),
                    })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.sort, Sort::Name, sh.t("un.sort.name"));
                        ui.selectable_value(&mut self.sort, Sort::Size, sh.t("un.sort.size"));
                        ui.selectable_value(&mut self.sort, Sort::Date, sh.t("un.sort.date"));
                    });
                if ui.add_enabled(self.list.is_none(), egui::Button::new(sh.t("btn.rescan"))).clicked() {
                    self.reload(ui.ctx());
                }
                if self.list.is_some() {
                    ui.spinner();
                }
            });
            ui.add_space(4.0);
            self.ensure_visible();
            let programs = &self.programs;
            let cached_idx = &self.cached_idx;
            let selected = &mut self.selected;
            TableBuilder::new(ui)
                .striped(true)
                .resizable(true)
                .auto_shrink([false, false])
                .cell_layout(Layout::left_to_right(Align::Center))
                .column(Column::exact(28.0))
                .column(Column::initial(300.0).at_least(150.0).clip(true))
                .column(Column::initial(180.0).at_least(80.0).clip(true))
                .column(Column::initial(100.0).clip(true))
                .column(Column::exact(80.0))
                .column(Column::remainder().at_least(90.0))
                .header(26.0, |mut h| {
                    h.col(|_| {});
                    for key in ["col.name", "un.col.publisher", "un.col.version", "col.size", "un.col.date"] {
                        h.col(|ui| {
                            ui.label(RichText::new(sh.t(key)).strong().color(MUTED));
                        });
                    }
                })
                .body(|body| {
                    body.rows(26.0, cached_idx.len(), |mut row| {
                        let p = &programs[cached_idx[row.index()]];
                        row.col(|ui| {
                            let mut on = selected.contains(&p.id);
                            if ui.add(egui::Checkbox::without_text(&mut on)).changed() {
                                if on {
                                    selected.insert(p.id.clone());
                                } else {
                                    selected.remove(&p.id);
                                }
                            }
                        });
                        row.col(|ui| {
                            if p.is_store() {
                                theme::badge(ui, if p.builtin { sh.t("un.badge.builtin") } else { "Store" }, if p.builtin { WARN } else { ACCENT });
                            }
                            let r = ui.add(egui::Label::new(RichText::new(&p.name).strong()).truncate().sense(egui::Sense::click()));
                            if r.clicked() {
                                if selected.contains(&p.id) {
                                    selected.remove(&p.id);
                                } else {
                                    selected.insert(p.id.clone());
                                }
                            }
                            if let Some(loc) = &p.install_location {
                                r.on_hover_text(loc.display().to_string());
                            }
                        });
                        row.col(|ui| {
                            ui.add(egui::Label::new(RichText::new(&p.publisher).color(MUTED)).truncate());
                        });
                        row.col(|ui| {
                            ui.add(egui::Label::new(RichText::new(&p.version).small().color(MUTED)).truncate());
                        });
                        row.col(|ui| {
                            if p.size > 0 {
                                ui.label(util::size(p.size));
                            }
                        });
                        row.col(|ui| {
                            ui.label(RichText::new(p.install_date.as_deref().unwrap_or("")).color(MUTED));
                        });
                    });
                });
        });
    }

    fn start_job(&mut self, force: bool) {
        let programs: Vec<Program> = self.programs.iter().filter(|p| self.selected.contains(&p.id)).cloned().collect();
        if programs.is_empty() {
            return;
        }
        self.job = Some(Job {
            force,
            programs,
            stage: Stage::Confirm,
            run: None,
            scan: None,
            remove: None,
            review: Vec::new(),
            outcomes: Vec::new(),
            report: None,
        });
    }

    fn job_window(&mut self, ctx: &egui::Context, sh: &mut Shared) {
        let Some(job) = &mut self.job else { return };
        // Kick off the next background step.
        if job.stage == Stage::Uninstalling && job.run.is_none() {
            let list = job.programs.clone();
            let quiet = list.len() > 1;
            job.run = Some(Task::spawn(ctx, move |p| {
                p.set_total(list.len() as u64);
                let mut out = Vec::new();
                for prog in &list {
                    if p.is_cancelled() {
                        break;
                    }
                    p.set_message(prog.name.clone());
                    let plan = uninstall::plan(prog, quiet);
                    out.push((prog.name.clone(), uninstall::run_uninstaller(&plan, p)));
                    p.inc_done(1);
                }
                out
            }));
        }
        if job.stage == Stage::Scanning && job.scan.is_none() {
            let list = job.programs.clone();
            job.scan = Some(Task::spawn(ctx, move |_| {
                let installed = programs::list_all();
                let ids: HashSet<&String> = list.iter().map(|p| &p.id).collect();
                let others: Vec<Program> = installed.iter().filter(|p| !ids.contains(&p.id)).cloned().collect();
                let found = list
                    .iter()
                    .map(|p| {
                        let still = installed.iter().any(|i| i.id == p.id);
                        (p.clone(), uninstall::find_remnants(p, &others), still)
                    })
                    .collect();
                (found, installed)
            }));
        }

        let mut close = false;
        let title = if job.force { sh.t("un.force") } else { sh.t("un.uninstall") };
        egui::Window::new(RichText::new(title).strong())
            .id(egui::Id::new("un_job"))
            .collapsible(false)
            .resizable(true)
            .default_size([760.0, 520.0])
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| match job.stage {
                Stage::Confirm => {
                    let names: Vec<&str> = job.programs.iter().map(|p| p.name.as_str()).collect();
                    ui.label(RichText::new(names.join("、")).strong());
                    ui.add_space(6.0);
                    ui.label(sh.t(if job.force { "un.confirm.force" } else { "un.confirm.normal" }));
                    if job.programs.iter().any(|p| p.builtin) {
                        ui.add_space(4.0);
                        ui.label(RichText::new(sh.t("un.confirm.builtin")).color(WARN));
                    }
                    if job.programs.len() > 1 && !job.force {
                        ui.add_space(4.0);
                        ui.label(RichText::new(sh.t("un.confirm.batch")).small().color(MUTED));
                    }
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        let ok = if job.force { theme::danger(ui, sh.t("un.force"), true) } else { theme::primary(ui, sh.t("un.uninstall"), true) };
                        if ok.clicked() {
                            job.stage = if job.force { Stage::Scanning } else { Stage::Uninstalling };
                        }
                        if theme::secondary(ui, sh.t("btn.cancel"), true).clicked() {
                            close = true;
                        }
                    });
                }
                Stage::Uninstalling => {
                    if let Some(t) = &job.run {
                        let p = &t.progress;
                        ui.label(RichText::new(sh.t("un.running").replace("{name}", &p.message())).strong());
                        ui.label(RichText::new(sh.t("un.running.hint")).small().color(MUTED));
                        ui.add_space(8.0);
                        if progress_row(ui, sh, p.fraction(), "") {
                            p.cancel();
                        }
                    }
                }
                Stage::Scanning => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(sh.t("un.scanning"));
                    });
                }
                Stage::Review => Self::review_ui(ui, sh, job, ctx),
                Stage::Removing => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(sh.t("un.removing"));
                    });
                    if let Some(t) = &job.remove {
                        ui.add(egui::ProgressBar::new(t.progress.fraction().unwrap_or(0.0)).fill(theme::ACCENT_DIM));
                    }
                }
                Stage::Done => {
                    if let Some(rep) = &job.report {
                        report_ui(ui, sh, rep);
                    } else {
                        ui.label(RichText::new(sh.t("un.done.nothing")).color(OK));
                    }
                    ui.add_space(10.0);
                    if theme::primary(ui, sh.t("btn.close"), true).clicked() {
                        close = true;
                    }
                }
            });
        if close {
            let refresh = job.stage == Stage::Done;
            self.job = None;
            self.selected.clear();
            if refresh {
                self.reload(ctx);
            }
        }
    }

    fn review_ui(ui: &mut egui::Ui, sh: &Shared, job: &mut Job, ctx: &egui::Context) {
        for (name, o) in &job.outcomes {
            if let Some(e) = &o.error {
                ui.label(RichText::new(format!("{name}: {e}")).small().color(WARN));
            }
        }
        let total: usize = job.review.iter().map(|(_, r, _)| r.len()).sum();
        if total == 0 {
            ui.label(RichText::new(sh.t("un.clean")).color(OK));
            ui.add_space(10.0);
            if theme::primary(ui, sh.t("btn.close"), true).clicked() {
                job.stage = Stage::Done;
            }
            return;
        }
        let (n, bytes) = job
            .review
            .iter()
            .flat_map(|(_, r, _)| r.iter())
            .filter(|(_, t)| *t)
            .fold((0usize, 0u64), |(n, b), (r, _)| (n + 1, b + r.size));
        ui.label(RichText::new(sh.t("un.review.head").replace("{n}", &total.to_string())).strong());
        ui.label(RichText::new(sh.t("un.review.hint")).small().color(MUTED));
        ui.add_space(6.0);
        egui::ScrollArea::vertical().max_height(340.0).auto_shrink([false, true]).show(ui, |ui| {
            for (prog, items, still) in &mut job.review {
                ui.label(RichText::new(&prog.name).strong().color(ACCENT));
                if *still && !job.force {
                    ui.label(RichText::new(sh.t("un.still_installed")).small().color(WARN));
                }
                if items.is_empty() {
                    ui.label(RichText::new(sh.t("un.none_found")).small().color(MUTED));
                }
                for (r, on) in items.iter_mut() {
                    ui.horizontal(|ui| {
                        ui.add(egui::Checkbox::without_text(on));
                        theme::badge(ui, sh.t(kind_key(&r.kind)), if matches!(r.kind, RemnantKind::Registry(_)) { WARN } else { MUTED });
                        let w = (ui.available_width() - 90.0).max(100.0);
                        ui.allocate_ui_with_layout(egui::vec2(w, 20.0), Layout::left_to_right(Align::Center), |ui| {
                            ui.set_min_width(w);
                            ui.add(egui::Label::new(r.label()).truncate());
                        });
                        if r.size > 0 {
                            ui.label(RichText::new(util::size(r.size)).small().strong());
                        }
                    });
                }
                ui.add_space(6.0);
            }
        });
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            let label = sh.t("un.remove_selected").replace("{n}", &n.to_string()).replace("{size}", &util::size(bytes));
            if theme::danger(ui, &label, n > 0).clicked() {
                let items: Vec<Remnant> =
                    job.review.iter().flat_map(|(_, r, _)| r.iter()).filter(|(_, t)| *t).map(|(r, _)| r.clone()).collect();
                job.remove = Some(Task::spawn(ctx, move |p| uninstall::remove_remnants(&items, p)));
                job.stage = Stage::Removing;
            }
            if theme::secondary(ui, sh.t("un.skip"), true).clicked() {
                job.stage = Stage::Done;
            }
        });
    }

    fn orphans_tab(&mut self, ui: &mut egui::Ui, sh: &mut Shared) {
        ui.horizontal(|ui| {
            ui.label(RichText::new(sh.t("un.orphans.hint")).small().color(MUTED));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let sel: Vec<&Orphan> =
                    self.orphans.iter().chain(&self.msi_orphans).filter(|o| self.orphan_sel.contains(&o.path)).collect();
                let bytes: u64 = sel.iter().map(|o| o.size).sum();
                let label = sh.t("btn.delete_selected").replace("{n}", &sel.len().to_string()).replace("{size}", &util::size(bytes));
                if theme::danger(ui, &label, !sel.is_empty() && !self.busy()).clicked() {
                    self.orphan_confirm = true;
                }
                if ui.add_enabled(self.orphan_scan.is_none(), egui::Button::new(sh.t("btn.rescan"))).clicked() {
                    self.scan_orphans(ui.ctx(), sh.elevated);
                }
            });
        });
        ui.add_space(6.0);
        if let Some(t) = &self.orphan_scan {
            theme::card(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(sh.t("un.orphans.scanning"));
                });
                ui.label(RichText::new(t.progress.message()).small().color(MUTED));
            });
            return;
        }
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            ui.label(RichText::new(sh.t("un.orphans.folders")).strong().color(MUTED));
            if self.orphans.is_empty() {
                ui.label(RichText::new(sh.t("un.orphans.none")).color(OK));
            }
            orphan_rows(ui, sh, &self.orphans, &mut self.orphan_sel);
            ui.add_space(12.0);
            ui.label(RichText::new(sh.t("un.msi.title")).strong().color(MUTED));
            if !sh.elevated {
                ui.label(RichText::new(sh.t("un.msi.admin")).small().color(WARN));
            } else if self.msi_orphans.is_empty() {
                ui.label(RichText::new(sh.t("un.msi.none")).color(OK));
            } else {
                ui.label(RichText::new(sh.t("un.msi.hint")).small().color(MUTED));
                orphan_rows(ui, sh, &self.msi_orphans, &mut self.orphan_sel);
            }
        });
    }

    fn orphan_confirm_dialog(&mut self, ctx: &egui::Context, sh: &Shared) {
        if !self.orphan_confirm {
            return;
        }
        let items: Vec<Remnant> = self
            .orphans
            .iter()
            .map(|o| (o, RemnantKind::Folder(o.path.clone())))
            .chain(self.msi_orphans.iter().map(|o| (o, RemnantKind::File(o.path.clone()))))
            .filter(|(o, _)| self.orphan_sel.contains(&o.path))
            .map(|(o, kind)| Remnant { kind, size: o.size, sure: false })
            .collect();
        let bytes: u64 = items.iter().map(|r| r.size).sum();
        let body = sh.t("delete.confirm.recycle").replace("{n}", &items.len().to_string()).replace("{size}", &util::size(bytes));
        match confirm_dialog(ctx, sh, sh.t("delete.confirm.title"), &body, sh.t("btn.delete"), true) {
            Some(true) => {
                self.orphan_confirm = false;
                self.orphan_sel.clear();
                self.orphan_remove = Some(Task::spawn(ctx, move |p| uninstall::remove_remnants(&items, p)));
            }
            Some(false) => self.orphan_confirm = false,
            None => {}
        }
    }
}

fn orphan_rows(ui: &mut egui::Ui, sh: &Shared, list: &[Orphan], sel: &mut HashSet<PathBuf>) {
    for o in list {
        ui.horizontal(|ui| {
            let mut on = sel.contains(&o.path);
            if ui.add(egui::Checkbox::without_text(&mut on)).changed() {
                if on {
                    sel.insert(o.path.clone());
                } else {
                    sel.remove(&o.path);
                }
            }
            let w = (ui.available_width() - 220.0).max(120.0);
            ui.allocate_ui_with_layout(egui::vec2(w, 20.0), Layout::left_to_right(Align::Center), |ui| {
                ui.set_min_width(w);
                ui.add(egui::Label::new(o.path.display().to_string()).truncate());
            });
            ui.add_sized([76.0, 20.0], egui::Label::new(RichText::new(util::size(o.size)).strong()));
            ui.label(RichText::new(util::date(o.modified)).small().color(MUTED));
            if ui.small_button("📂").on_hover_text(sh.t("ctx.reveal")).clicked() {
                util::reveal(&o.path);
            }
        });
    }
}

fn report_ui(ui: &mut egui::Ui, sh: &Shared, rep: &RemovalReport) {
    let head = sh.t("un.done").replace("{n}", &rep.removed.to_string()).replace("{size}", &util::size(rep.freed));
    ui.label(RichText::new(head).strong().color(OK));
    if let Some(b) = &rep.backup {
        ui.horizontal(|ui| {
            ui.label(RichText::new(sh.t("un.backup")).small().color(MUTED));
            if ui.small_button("📂").clicked() {
                util::open_folder(b);
            }
        });
    }
    if !rep.failed.is_empty() {
        ui.add_space(6.0);
        ui.label(RichText::new(sh.t("un.failed").replace("{n}", &rep.failed.len().to_string())).color(WARN));
        egui::ScrollArea::vertical().max_height(160.0).show(ui, |ui| {
            for (what, why) in &rep.failed {
                ui.label(RichText::new(format!("{what} — {why}")).small().color(MUTED));
            }
        });
    }
}

fn notify_report(sh: &mut Shared, rep: &RemovalReport) {
    let mut msg = sh.t("un.done").replace("{n}", &rep.removed.to_string()).replace("{size}", &util::size(rep.freed));
    if !rep.failed.is_empty() {
        msg += &sh.t("delete.failed").replace("{n}", &rep.failed.len().to_string());
    }
    sh.notify(msg, rep.removed == 0 && !rep.failed.is_empty());
}
