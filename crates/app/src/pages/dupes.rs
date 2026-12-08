//! Duplicate files page.

use super::{confirm_dialog, progress_row};
use crate::app::Shared;
use crate::task::Task;
use crate::theme::{self, ACCENT, MUTED};
use crate::util;
use egui::{self, Align, Layout, RichText};
use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Duration;
use featherdisk_core::delete::{self, UserDeleteMode, UserDeleteReport};
use featherdisk_core::dupes::{self, DupGroup};

const MIN_SIZES: [(u64, &str); 5] =
    [(1, "min.any"), (100 << 10, "100 KB"), (1 << 20, "1 MB"), (10 << 20, "10 MB"), (100 << 20, "100 MB")];
const PER_PAGE: usize = 50;

#[derive(Default)]
pub struct DupesPage {
    task: Option<Task<Vec<DupGroup>>>,
    groups: Vec<DupGroup>,
    sel: Vec<Vec<bool>>,
    scanned: bool,
    page: usize,
    elapsed: Option<Duration>,
    deleted: HashSet<PathBuf>,
    confirm: Option<Vec<(PathBuf, u64)>>,
    delete_task: Option<Task<(UserDeleteReport, u64)>>,
}

impl DupesPage {
    pub fn busy(&self) -> bool {
        self.task.is_some() || self.delete_task.is_some()
    }

    pub fn poll(&mut self, sh: &mut Shared) {
        if let Some(task) = &mut self.task {
            let elapsed = task.elapsed();
            if let Some(r) = task.poll() {
                self.task = None;
                match r {
                    Ok(groups) => {
                        self.sel = groups.iter().map(dupes::auto_select).collect();
                        self.groups = groups;
                        self.scanned = true;
                        self.page = 0;
                        self.elapsed = Some(elapsed);
                        self.deleted.clear();
                    }
                    Err(_) => {
                        let m = sh.t("err.crash");
                        sh.notify(m, true);
                    }
                }
            }
        }
        if let Some(r) = self.delete_task.as_mut().and_then(|t| t.poll()) {
            self.delete_task = None;
            match r {
                Ok((rep, freed)) => {
                    let mut msg = sh
                        .t("delete.done")
                        .replace("{n}", &util::num(rep.deleted.len() as u64))
                        .replace("{size}", &util::size(freed));
                    if !rep.failed.is_empty() {
                        msg += &sh.t("delete.failed").replace("{n}", &rep.failed.len().to_string());
                    }
                    sh.notify(msg, !rep.failed.is_empty() && rep.deleted.is_empty());
                    self.deleted.extend(rep.deleted);
                }
                Err(_) => {
                    let m = sh.t("err.crash");
                    sh.notify(m, true);
                }
            }
        }
    }

    fn selection_stats(&self) -> (usize, u64) {
        self.groups.iter().zip(&self.sel).fold((0usize, 0u64), |acc, (g, s)| {
            let count = g.files.iter().zip(s).filter(|(f, &on)| on && !self.deleted.contains(&f.path)).count();
            (acc.0 + count, acc.1 + count as u64 * g.size)
        })
    }

    fn selection(&self) -> Vec<(PathBuf, u64)> {
        self.groups
            .iter()
            .zip(&self.sel)
            .flat_map(|(g, s)| {
                g.files
                    .iter()
                    .zip(s)
                    .filter(|(f, &on)| on && !self.deleted.contains(&f.path))
                    .map(move |(f, _)| (f.path.clone(), g.size))
            })
            .collect()
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, sh: &mut Shared) {
        theme::page_header(ui, sh.t("dupes.title"), sh.t("dupes.subtitle"));
        self.controls(ui, sh);
        ui.add_space(8.0);

        if let Some(task) = &self.task {
            let p = &task.progress;
            let text = match p.phase() {
                dupes::PHASE_PREFIX => sh.t("dupes.phase2").to_string(),
                dupes::PHASE_FULL => sh.t("dupes.phase3").replace("{size}", &util::size(p.bytes())),
                _ => sh.t("dupes.phase1").replace("{n}", &util::num(p.items())),
            };
            let frac = if p.phase() == dupes::PHASE_LIST { None } else { p.fraction() };
            theme::card(ui, |ui| {
                if progress_row(ui, sh, frac, &text) {
                    p.cancel();
                }
            });
            return;
        }
        if !self.scanned {
            theme::card(ui, |ui| {
                ui.label(RichText::new(sh.t("dupes.empty")).color(MUTED));
            });
            return;
        }
        if self.groups.is_empty() {
            theme::card(ui, |ui| {
                ui.label(RichText::new(sh.t("dupes.none")).color(theme::OK));
            });
            return;
        }
        self.results(ui, sh);
        self.confirm_delete(ui.ctx(), sh);
    }

    fn controls(&mut self, ui: &mut egui::Ui, sh: &mut Shared) {
        let busy = self.busy();
        theme::card(ui, |ui| {
            ui.label(RichText::new(sh.t("dupes.where")).small().color(MUTED));
            let mut remove = None;
            for (i, r) in sh.s.dupe_roots.iter().enumerate() {
                ui.horizontal(|ui| {
                    ui.label(format!("📁  {}", r.display()));
                    if ui.add_enabled(!busy, egui::Button::new("✖").small()).on_hover_text(sh.t("btn.remove")).clicked() {
                        remove = Some(i);
                    }
                });
            }
            if let Some(i) = remove {
                sh.s.dupe_roots.remove(i);
            }
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if ui.add_enabled(!busy, egui::Button::new(sh.t("dupes.add_folder"))).clicked() {
                    if let Some(dirs) = rfd::FileDialog::new().pick_folders() {
                        for d in dirs {
                            if !sh.s.dupe_roots.contains(&d) {
                                sh.s.dupe_roots.push(d);
                            }
                        }
                    }
                }
                ui.add_space(12.0);
                ui.label(sh.t("dupes.min_size"));
                let idx = sh.s.dupe_min_idx.min(MIN_SIZES.len() - 1);
                let label = |i: usize| {
                    let l = MIN_SIZES[i].1;
                    if l.starts_with("min.") { sh.t(l).to_string() } else { l.to_string() }
                };
                let mut new_idx = idx;
                ui.add_enabled_ui(!busy, |ui| {
                    egui::ComboBox::from_id_salt("min_size").selected_text(label(idx)).show_ui(ui, |ui| {
                        for i in 0..MIN_SIZES.len() {
                            ui.selectable_value(&mut new_idx, i, label(i));
                        }
                    });
                });
                sh.s.dupe_min_idx = new_idx;
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let can = !busy && !sh.s.dupe_roots.is_empty();
                    if theme::primary(ui, sh.t("dupes.start"), can).clicked() {
                        let roots = sh.s.dupe_roots.clone();
                        let min = MIN_SIZES[sh.s.dupe_min_idx.min(MIN_SIZES.len() - 1)].0;
                        self.task = Some(Task::spawn(ui.ctx(), move |p| dupes::find(&roots, min, p)));
                    }
                });
            });
        });
    }

    fn results(&mut self, ui: &mut egui::Ui, sh: &mut Shared) {
        let wasted: u64 = self.groups.iter().map(|g| g.wasted()).sum();
        let (sel_count, sel_bytes) = self.selection_stats();
        theme::card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    let head = sh.t("dupes.found").replace("{n}", &util::num(self.groups.len() as u64));
                    ui.label(RichText::new(head).strong());
                    let line = sh.t("dupes.wasted").replace("{size}", &util::size(wasted));
                    let line = match self.elapsed {
                        Some(e) => format!("{line} · {}", util::secs(e)),
                        None => line,
                    };
                    ui.label(RichText::new(line).color(ACCENT));
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let label = sh
                        .t("btn.delete_selected")
                        .replace("{n}", &sel_count.to_string())
                        .replace("{size}", &util::size(sel_bytes));
                    if theme::danger(ui, &label, sel_count > 0 && !self.busy()).clicked() {
                        self.confirm = Some(self.selection());
                    }
                    if ui.button(sh.t("btn.none")).clicked() {
                        for s in &mut self.sel {
                            s.iter_mut().for_each(|x| *x = false);
                        }
                    }
                    if ui.button(sh.t("dupes.auto")).on_hover_text(sh.t("dupes.auto.tip")).clicked() {
                        self.sel = self.groups.iter().map(dupes::auto_select).collect();
                    }
                });
            });
        });
        ui.add_space(6.0);

        let pages = self.groups.len().div_ceil(PER_PAGE);
        if pages > 1 {
            ui.horizontal(|ui| {
                if ui.add_enabled(self.page > 0, egui::Button::new("◀")).clicked() {
                    self.page -= 1;
                }
                ui.label(format!("{} / {}", self.page + 1, pages));
                if ui.add_enabled(self.page + 1 < pages, egui::Button::new("▶")).clicked() {
                    self.page += 1;
                }
            });
        }

        let mut keep_one = false;
        let start = self.page * PER_PAGE;
        let end = (start + PER_PAGE).min(self.groups.len());
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            for gi in start..end {
                let g = &self.groups[gi];
                let sel = &mut self.sel[gi];
                egui::Frame::new()
                    .fill(theme::CARD)
                    .stroke(egui::Stroke::new(1.0_f32,theme::BORDER))
                    .corner_radius(8)
                    .inner_margin(egui::Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        let name = g.files[0].path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(name).strong());
                            ui.label(
                                RichText::new(format!("{} × {}", util::size(g.size), g.files.len())).color(MUTED),
                            );
                        });
                        for (fi, f) in g.files.iter().enumerate() {
                            let gone = self.deleted.contains(&f.path);
                            ui.horizontal(|ui| {
                                let mut on = sel[fi];
                                if ui.add_enabled(!gone, egui::Checkbox::without_text(&mut on)).changed() {
                                    let others_all = sel
                                        .iter()
                                        .enumerate()
                                        .all(|(j, &x)| j == fi || x || self.deleted.contains(&g.files[j].path));
                                    if on && others_all {
                                        keep_one = true;
                                    } else {
                                        sel[fi] = on;
                                    }
                                }
                                let mut text = RichText::new(f.path.display().to_string());
                                if gone {
                                    text = text.strikethrough().color(MUTED);
                                } else if !sel[fi] {
                                    text = text.color(theme::OK);
                                }
                                let w = (ui.available_width() - 150.0).max(100.0);
                                ui.allocate_ui_with_layout(egui::vec2(w, 20.0), Layout::left_to_right(Align::Center), |ui| {
                                    ui.set_min_width(w);
                                    ui.add(egui::Label::new(text).truncate());
                                });
                                ui.label(RichText::new(util::date(f.modified)).small().color(MUTED));
                                if ui.small_button("📂").on_hover_text(sh.t("ctx.reveal")).clicked() {
                                    util::reveal(&f.path);
                                }
                            });
                        }
                    });
                ui.add_space(4.0);
            }
        });
        if keep_one {
            let m = sh.t("dupes.keep_one");
            sh.notify(m, true);
        }
    }

    fn confirm_delete(&mut self, ctx: &egui::Context, sh: &Shared) {
        let Some(list) = &self.confirm else { return };
        let mode = if sh.s.recycle { UserDeleteMode::RecycleBin } else { UserDeleteMode::Permanent };
        let bytes: u64 = list.iter().map(|x| x.1).sum();
        let key = if mode == UserDeleteMode::RecycleBin { "delete.confirm.recycle" } else { "delete.confirm.permanent" };
        let body = sh.t(key).replace("{n}", &util::num(list.len() as u64)).replace("{size}", &util::size(bytes));
        match confirm_dialog(ctx, sh, sh.t("delete.confirm.title"), &body, sh.t("btn.delete"), true) {
            Some(true) => {
                let list = self.confirm.take().unwrap_or_default();
                self.delete_task = Some(Task::spawn(ctx, move |p| {
                    let paths: Vec<PathBuf> = list.iter().map(|x| x.0.clone()).collect();
                    let rep = delete::delete_user_files(&paths, mode, p);
                    let done: HashSet<&PathBuf> = rep.deleted.iter().collect();
                    let freed = list.iter().filter(|x| done.contains(&x.0)).map(|x| x.1).sum();
                    (rep, freed)
                }));
            }
            Some(false) => self.confirm = None,
            None => {}
        }
    }
}
