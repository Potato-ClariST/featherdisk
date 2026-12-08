//! Space analyzer: folder tree, largest files and file types.

use super::{confirm_dialog, progress_row};
use crate::app::Shared;
use crate::task::Task;
use crate::theme::{self, ACCENT, MUTED, WARN};
use crate::util;
use egui::{self, Align, Layout, RichText};
use egui_extras::{Column, TableBuilder};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use featherdisk_core::delete::{self, UserDeleteMode, UserDeleteReport};
use featherdisk_core::drives::{self, DriveInfo};
use featherdisk_core::scan::{DirFiles, FxHashMap, ScanMethod, ScanResult, ScanTree};
use featherdisk_core::{mft, walker};

#[derive(Clone, PartialEq)]
enum Target {
    Drive(char),
    Folder(PathBuf),
}

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Tree,
    Files,
    Types,
}

enum Action {
    Reveal(PathBuf),
    Delete(PathBuf, u64),
}

/// (result, reason the MFT scan was not used)
type ScanOut = Option<(ScanResult, Option<String>)>;

pub struct AnalyzerPage {
    drives: Vec<DriveInfo>,
    target: Target,
    task: Option<Task<ScanOut>>,
    result: Option<ScanResult>,
    fallback: Option<String>,
    tab: Tab,
    filter: String,
    selected: HashSet<PathBuf>,
    deleted: HashSet<PathBuf>,
    dir_files: FxHashMap<u32, Option<DirFiles>>,
    pending: Option<Vec<(PathBuf, u64)>>,
    delete_task: Option<Task<(UserDeleteReport, u64)>>,
}

const MAX_ROWS: usize = 200;

impl AnalyzerPage {
    pub fn new() -> Self {
        let drives = drives::list();
        let sys = std::env::var("SystemDrive").ok().and_then(|d| d.chars().next()).unwrap_or('C');
        let first = drives.iter().find(|d| d.letter == sys).or(drives.first()).map_or('C', |d| d.letter);
        AnalyzerPage {
            drives,
            target: Target::Drive(first),
            task: None,
            result: None,
            fallback: None,
            tab: Tab::Tree,
            filter: String::new(),
            selected: HashSet::new(),
            deleted: HashSet::new(),
            dir_files: FxHashMap::default(),
            pending: None,
            delete_task: None,
        }
    }

    pub fn busy(&self) -> bool {
        self.task.is_some() || self.delete_task.is_some()
    }

    fn drive(&self, letter: char) -> Option<&DriveInfo> {
        self.drives.iter().find(|d| d.letter == letter)
    }

    fn uses_mft(&self, elevated: bool) -> bool {
        match &self.target {
            Target::Drive(l) => elevated && self.drive(*l).is_some_and(|d| d.is_ntfs()),
            Target::Folder(_) => false,
        }
    }

    fn start(&mut self, ctx: &egui::Context, elevated: bool) {
        let use_mft = self.uses_mft(elevated);
        let target = self.target.clone();
        self.result = None;
        self.fallback = None;
        self.selected.clear();
        self.deleted.clear();
        self.dir_files.clear();
        self.task = Some(Task::spawn(ctx, move |p| match target {
            Target::Drive(l) => {
                let root = PathBuf::from(format!("{l}:\\"));
                if use_mft {
                    match mft::scan_volume(l, p) {
                        Ok(r) => Some((r, None)),
                        Err(_) if p.is_cancelled() => None,
                        Err(e) => {
                            p.set_total(0);
                            Some((walker::scan(&root, p), Some(e.to_string())))
                        }
                    }
                } else {
                    Some((walker::scan(&root, p), None))
                }
            }
            Target::Folder(path) => Some((walker::scan(&path, p), None)),
        }));
    }

    pub fn poll(&mut self, sh: &mut Shared) {
        if let Some(r) = self.task.as_mut().and_then(|t| t.poll()) {
            self.task = None;
            self.drives = drives::list();
            match r {
                Ok(Some((res, fallback))) => {
                    self.result = Some(res);
                    self.fallback = fallback;
                }
                Ok(None) => {}
                Err(_) => {
                    let m = sh.t("err.crash");
                    sh.notify(m, true);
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
                    for p in rep.deleted {
                        self.selected.remove(&p);
                        self.deleted.insert(p);
                    }
                }
                Err(_) => {
                    let m = sh.t("err.crash");
                    sh.notify(m, true);
                }
            }
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, sh: &mut Shared) {
        theme::page_header(ui, sh.t("analyzer.title"), sh.t("analyzer.subtitle"));
        self.controls(ui, sh);
        ui.add_space(8.0);

        if let Some(task) = &self.task {
            let p = &task.progress;
            let text = match p.fraction() {
                Some(_) => sh.t("analyzer.reading_mft").to_string(),
                None => sh
                    .t("analyzer.scanning")
                    .replace("{n}", &util::num(p.items()))
                    .replace("{size}", &util::size(p.bytes()))
                    .replace("{t}", &util::secs(task.elapsed())),
            };
            theme::card(ui, |ui| {
                if progress_row(ui, sh, p.fraction(), &text) {
                    p.cancel();
                }
                if p.fraction().is_none() {
                    ui.label(RichText::new(p.message()).small().color(MUTED));
                }
            });
            return;
        }

        if self.result.is_none() {
            theme::card(ui, |ui| {
                ui.label(RichText::new(sh.t("analyzer.empty")).color(MUTED));
            });
            return;
        }
        self.summary(ui, sh);
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            for (tab, key) in [(Tab::Tree, "tab.tree"), (Tab::Files, "tab.files"), (Tab::Types, "tab.types")] {
                ui.selectable_value(&mut self.tab, tab, RichText::new(sh.t(key)).size(15.0));
            }
        });
        ui.separator();
        let mut actions = Vec::new();
        match self.tab {
            Tab::Tree => self.tree_tab(ui, sh, &mut actions),
            Tab::Files => self.files_tab(ui, sh, &mut actions),
            Tab::Types => self.types_tab(ui, sh),
        }
        for a in actions {
            match a {
                Action::Reveal(p) => util::reveal(&p),
                Action::Delete(p, size) => self.pending = Some(vec![(p, size)]),
            }
        }
        self.confirm_delete(ui.ctx(), sh);
    }

    fn controls(&mut self, ui: &mut egui::Ui, sh: &mut Shared) {
        theme::card(ui, |ui| {
            ui.horizontal(|ui| {
                let label = match &self.target {
                    Target::Drive(l) => self.drive(*l).map_or(format!("{l}:\\"), drive_label),
                    Target::Folder(p) => format!("📁 {}", p.display()),
                };
                ui.add_enabled_ui(!self.busy(), |ui| {
                    egui::ComboBox::from_id_salt("drive")
                        .selected_text(label)
                        .width(320.0)
                        .show_ui(ui, |ui| {
                            for d in &self.drives {
                                ui.selectable_value(&mut self.target, Target::Drive(d.letter), drive_label(d));
                            }
                        });
                    if ui.button(sh.t("analyzer.pick_folder")).clicked() {
                        if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                            self.target = Target::Folder(dir);
                        }
                    }
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if theme::primary(ui, sh.t("analyzer.start"), !self.busy()).clicked() {
                        self.start(ui.ctx(), sh.elevated);
                    }
                });
            });
            let (hint, color) = if self.uses_mft(sh.elevated) {
                (sh.t("analyzer.mode_mft"), ACCENT)
            } else if matches!(self.target, Target::Drive(_)) && !sh.elevated {
                (sh.t("analyzer.mode_walk_admin"), MUTED)
            } else {
                (sh.t("analyzer.mode_walk"), MUTED)
            };
            ui.label(RichText::new(hint).small().color(color));
        });
    }

    fn summary(&self, ui: &mut egui::Ui, sh: &Shared) {
        let Some(r) = &self.result else { return };
        theme::card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(r.root_path.display().to_string()).strong().size(16.0));
                ui.label(RichText::new(util::size(r.total_size())).strong().size(16.0).color(ACCENT));
                let (m, c) = match r.method {
                    ScanMethod::Mft => (sh.t("badge.mft"), ACCENT),
                    ScanMethod::Walker => (sh.t("badge.walker"), MUTED),
                };
                theme::badge(ui, m, c);
                if r.cancelled {
                    theme::badge(ui, sh.t("badge.partial"), WARN);
                }
            });
            let line = sh
                .t("analyzer.summary")
                .replace("{files}", &util::num(r.total_files()))
                .replace("{dirs}", &util::num(r.total_dirs))
                .replace("{t}", &util::secs(r.elapsed));
            ui.label(RichText::new(line).color(MUTED));
            if r.errors > 0 {
                let e = sh.t("analyzer.errors").replace("{n}", &util::num(r.errors));
                ui.label(RichText::new(e).small().color(MUTED));
            }
            if let Some(f) = &self.fallback {
                ui.label(RichText::new(format!("{} ({f})", sh.t("analyzer.fallback"))).small().color(WARN));
            }
        });
    }

    fn tree_tab(&mut self, ui: &mut egui::Ui, sh: &Shared, actions: &mut Vec<Action>) {
        let Self { result, deleted, dir_files, .. } = self;
        let Some(r) = result.as_ref() else { return };
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            Self::children(ui, sh, &r.tree, 0, &r.root_path, 0, deleted, dir_files, actions);
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn children(
        ui: &mut egui::Ui,
        sh: &Shared,
        tree: &ScanTree,
        dir_id: u32,
        path: &Path,
        depth: usize,
        deleted: &HashSet<PathBuf>,
        dir_files: &mut FxHashMap<u32, Option<DirFiles>>,
        actions: &mut Vec<Action>,
    ) {
        let node = tree.dir(dir_id);
        let total = node.size.max(1) as f32;
        let child_range = tree.children(dir_id);
        let child_len = child_range.len();
        for c_id in child_range.take(MAX_ROWS) {
            let c = tree.dir(c_id);
            let c_name = tree.name(c_id);
            let p = path.join(c_name);
            let id = ui.make_persistent_id(&p);
            egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, false)
                .show_header(ui, |ui| {
                    let icon = if tree.error(c_id) { "🔒" } else { "📁" };
                    row(ui, sh, icon, c_name, c.size, c.size as f32 / total, Some(c.file_count as u64), &p, true, false, actions);
                })
                .body(|ui| Self::children(ui, sh, tree, c_id, &p, depth + 1, deleted, dir_files, actions));
        }
        if child_len > MAX_ROWS {
            let more = sh.t("tree.more_dirs").replace("{n}", &util::num((child_len - MAX_ROWS) as u64));
            ui.label(RichText::new(more).small().color(MUTED));
        }
        if node.own_files > 0 {
            let pad = ui.spacing().icon_width + ui.spacing().item_spacing.x;
            let cached = dir_files.entry(dir_id).or_insert_with(|| walker::list_dir_files(path).ok());
            if let Some(df) = cached {
                for f in df.files.iter().take(MAX_ROWS) {
                    let p = path.join(&*f.name);
                    let gone = deleted.contains(&p);
                    ui.horizontal(|ui| {
                        ui.add_space(pad);
                        row(ui, sh, "📄", &f.name, f.size, f.size as f32 / total, None, &p, false, gone, actions);
                    });
                }
                if df.other_files > 0 {
                    ui.horizontal(|ui| {
                        ui.add_space(pad);
                        let label = sh.t("tree.small_files").replace("{n}", &util::num(df.other_files));
                        row(ui, sh, "…", &label, df.other_size, df.other_size as f32 / total, None, path, true, false, &mut Vec::new());
                    });
                }
            } else {
                let own_sz = tree.own_size(dir_id);
                ui.horizontal(|ui| {
                    ui.add_space(pad);
                    let label = sh.t("tree.small_files").replace("{n}", &util::num(node.own_files as u64));
                    row(ui, sh, "…", &label, own_sz, own_sz as f32 / total, None, path, true, false, &mut Vec::new());
                });
            }
        }
    }

    fn files_tab(&mut self, ui: &mut egui::Ui, sh: &mut Shared, actions: &mut Vec<Action>) {
        let busy = self.busy();
        let Self { result, selected, deleted, pending, filter, .. } = self;
        let Some(r) = result.as_ref() else { return };
        let selected_size: u64 = r.top_files.iter().filter(|f| selected.contains(&f.path)).map(|f| f.size).sum();
        ui.horizontal(|ui| {
            ui.add(egui::TextEdit::singleline(filter).hint_text(sh.t("files.filter")).desired_width(260.0));
            ui.label(RichText::new(sh.t("files.top").replace("{n}", &r.top_files.len().to_string())).small().color(MUTED));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let label = sh
                    .t("btn.delete_selected")
                    .replace("{n}", &selected.len().to_string())
                    .replace("{size}", &util::size(selected_size));
                if theme::danger(ui, &label, !selected.is_empty() && !busy).clicked() {
                    *pending = Some(
                        r.top_files
                            .iter()
                            .filter(|f| selected.contains(&f.path))
                            .map(|f| (f.path.clone(), f.size))
                            .collect(),
                    );
                }
                if !selected.is_empty() && ui.button(sh.t("btn.none")).clicked() {
                    selected.clear();
                }
            });
        });
        ui.add_space(4.0);
        let needle = filter.to_lowercase();
        let files: Vec<_> = r
            .top_files
            .iter()
            .filter(|f| needle.is_empty() || f.path.to_string_lossy().to_lowercase().contains(&needle))
            .collect();
        let deleted = &*deleted;
        TableBuilder::new(ui)
            .striped(true)
            .resizable(true)
            .auto_shrink([false, false])
            .cell_layout(Layout::left_to_right(Align::Center))
            .column(Column::exact(28.0))
            .column(Column::initial(280.0).at_least(120.0).clip(true))
            .column(Column::remainder().at_least(120.0).clip(true))
            .column(Column::exact(90.0))
            .column(Column::exact(96.0))
            .header(26.0, |mut h| {
                h.col(|_| {});
                for key in ["col.name", "col.folder", "col.size", "col.modified"] {
                    h.col(|ui| {
                        ui.label(RichText::new(sh.t(key)).strong().color(MUTED));
                    });
                }
            })
            .body(|body| {
                body.rows(26.0, files.len(), |mut row| {
                    let f = files[row.index()];
                    let gone = deleted.contains(&f.path);
                    row.col(|ui| {
                        let mut on = selected.contains(&f.path);
                        if ui.add_enabled(!gone, egui::Checkbox::without_text(&mut on)).changed() {
                            if on {
                                selected.insert(f.path.clone());
                            } else {
                                selected.remove(&f.path);
                            }
                        }
                    });
                    row.col(|ui| {
                        let name = f.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        let mut text = RichText::new(name);
                        if gone {
                            text = text.strikethrough().color(MUTED);
                        }
                        let resp = ui.add(egui::Label::new(text).truncate().sense(egui::Sense::click()));
                        if resp.double_clicked() {
                            actions.push(Action::Reveal(f.path.clone()));
                        }
                        resp.context_menu(|ui| {
                            if ui.button(sh.t("ctx.reveal")).clicked() {
                                actions.push(Action::Reveal(f.path.clone()));
                                ui.close_menu();
                            }
                            if !gone && ui.button(sh.t("ctx.delete")).clicked() {
                                actions.push(Action::Delete(f.path.clone(), f.size));
                                ui.close_menu();
                            }
                        });
                    });
                    row.col(|ui| {
                        let dir = f.path.parent().map(|p| p.display().to_string()).unwrap_or_default();
                        ui.add(egui::Label::new(RichText::new(dir).color(MUTED)).truncate());
                    });
                    row.col(|ui| {
                        ui.label(RichText::new(util::size(f.size)).strong());
                    });
                    row.col(|ui| {
                        ui.label(RichText::new(util::date(f.modified)).color(MUTED));
                    });
                });
            });
    }

    fn types_tab(&self, ui: &mut egui::Ui, sh: &Shared) {
        let Some(r) = &self.result else { return };
        let total = r.total_size().max(1) as f32;
        TableBuilder::new(ui)
            .striped(true)
            .auto_shrink([false, false])
            .cell_layout(Layout::left_to_right(Align::Center))
            .column(Column::initial(160.0))
            .column(Column::exact(110.0))
            .column(Column::exact(100.0))
            .column(Column::remainder())
            .header(26.0, |mut h| {
                for key in ["col.type", "col.count", "col.size", "col.share"] {
                    h.col(|ui| {
                        ui.label(RichText::new(sh.t(key)).strong().color(MUTED));
                    });
                }
            })
            .body(|body| {
                body.rows(26.0, r.ext_stats.len().min(500), |mut row| {
                    let e = &r.ext_stats[row.index()];
                    row.col(|ui| {
                        let name = if e.ext.is_empty() { sh.t("types.noext").to_string() } else { format!(".{}", e.ext) };
                        ui.label(RichText::new(name).strong());
                    });
                    row.col(|ui| {
                        ui.label(util::num(e.count));
                    });
                    row.col(|ui| {
                        ui.label(RichText::new(util::size(e.bytes)).strong());
                    });
                    row.col(|ui| {
                        let frac = e.bytes as f32 / total;
                        theme::bar(ui, frac, 160.0, 8.0, ACCENT);
                        ui.label(RichText::new(format!("{:.1}%", frac * 100.0)).small().color(MUTED));
                    });
                });
            });
    }

    fn confirm_delete(&mut self, ctx: &egui::Context, sh: &Shared) {
        let Some(list) = &self.pending else { return };
        let mode = if sh.s.recycle { UserDeleteMode::RecycleBin } else { UserDeleteMode::Permanent };
        let bytes: u64 = list.iter().map(|x| x.1).sum();
        let key = if mode == UserDeleteMode::RecycleBin { "delete.confirm.recycle" } else { "delete.confirm.permanent" };
        let body = sh.t(key).replace("{n}", &util::num(list.len() as u64)).replace("{size}", &util::size(bytes));
        match confirm_dialog(ctx, sh, sh.t("delete.confirm.title"), &body, sh.t("btn.delete"), true) {
            Some(true) => {
                let list = self.pending.take().unwrap_or_default();
                self.delete_task = Some(Task::spawn(ctx, move |p| {
                    let paths: Vec<PathBuf> = list.iter().map(|x| x.0.clone()).collect();
                    let rep = delete::delete_user_files(&paths, mode, p);
                    let done: HashSet<&PathBuf> = rep.deleted.iter().collect();
                    let freed = list.iter().filter(|x| done.contains(&x.0)).map(|x| x.1).sum();
                    (rep, freed)
                }));
            }
            Some(false) => self.pending = None,
            None => {}
        }
    }
}

fn drive_label(d: &DriveInfo) -> String {
    let name = if d.label.is_empty() { String::new() } else { format!(" {}", d.label) };
    format!("🖴 {}{}  ·  {} / {}  ({})", d.root(), name, util::size(d.used()), util::size(d.total), d.fs)
}

#[allow(clippy::too_many_arguments)]
fn row(
    ui: &mut egui::Ui,
    sh: &Shared,
    icon: &str,
    name: &str,
    size: u64,
    frac: f32,
    count: Option<u64>,
    path: &Path,
    is_dir: bool,
    gone: bool,
    actions: &mut Vec<Action>,
) {
    let name_w = (ui.available_width() - 330.0).max(120.0);
    let mut text = RichText::new(format!("{icon}  {name}"));
    if gone {
        text = text.strikethrough().color(MUTED);
    }
    let resp = ui
        .allocate_ui_with_layout(egui::vec2(name_w, 20.0), Layout::left_to_right(Align::Center), |ui| {
            ui.set_min_width(name_w);
            ui.add(egui::Label::new(text).truncate().sense(egui::Sense::click()))
        })
        .inner;
    theme::bar(ui, frac, 100.0, 8.0, if is_dir { ACCENT } else { theme::ACCENT_DIM });
    ui.add_sized([48.0, 20.0], egui::Label::new(RichText::new(format!("{:.1}%", frac * 100.0)).small().color(MUTED)));
    ui.add_sized([78.0, 20.0], egui::Label::new(RichText::new(util::size(size)).strong()));
    if let Some(c) = count {
        ui.add_sized([70.0, 20.0], egui::Label::new(RichText::new(util::num(c)).small().color(MUTED)));
    }
    if resp.double_clicked() {
        actions.push(Action::Reveal(path.to_path_buf()));
    }
    resp.context_menu(|ui| {
        if ui.button(sh.t("ctx.reveal")).clicked() {
            actions.push(Action::Reveal(path.to_path_buf()));
            ui.close_menu();
        }
        if !is_dir && !gone && ui.button(sh.t("ctx.delete")).clicked() {
            actions.push(Action::Delete(path.to_path_buf(), size));
            ui.close_menu();
        }
    });
}
