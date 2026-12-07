//! Scanning and cleaning junk categories. What the scan finds is exactly what
//! the clean step deletes.

use crate::delete::{self, remove_junk_file};
use crate::rules::{wildcard_match, Category, Target};
use crate::{recycle, Progress};
use rayon::prelude::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, SystemTime};

#[derive(Clone, Debug)]
pub struct FoundFile {
    pub path: PathBuf,
    pub size: u64,
}

#[derive(Clone, Debug, Default)]
pub struct CategoryScan {
    pub id: String,
    pub files: Vec<FoundFile>,
    /// Sub-folders that may be empty after cleaning, deepest first.
    pub dirs: Vec<PathBuf>,
    pub roots: Vec<PathBuf>,
    pub bytes: u64,
    /// Recycle Bin (bytes, items) when this category includes it.
    pub recycle: Option<(u64, u64)>,
    /// Some targets were skipped because we are not elevated.
    pub skipped_admin: bool,
}

impl CategoryScan {
    pub fn total_bytes(&self) -> u64 {
        self.bytes + self.recycle.map_or(0, |r| r.0)
    }
    pub fn total_items(&self) -> u64 {
        self.files.len() as u64 + self.recycle.map_or(0, |r| r.1)
    }
}

/// Newest of created / modified, so freshly extracted files with old
/// timestamps still count as new.
fn newest_time(meta: &fs::Metadata) -> SystemTime {
    let m = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
    let c = meta.created().unwrap_or(SystemTime::UNIX_EPOCH);
    m.max(c)
}

fn old_enough(meta: &fs::Metadata, cutoff: Option<SystemTime>) -> bool {
    cutoff.is_none_or(|c| newest_time(meta) <= c)
}

fn cutoff(min_age_hours: u64) -> Option<SystemTime> {
    (min_age_hours > 0).then(|| SystemTime::now() - Duration::from_secs(min_age_hours * 3600))
}

fn collect_dir(dir: &Path, cutoff: Option<SystemTime>, out: &mut CategoryScan, p: &Progress) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for entry in rd.flatten() {
        if p.is_cancelled() {
            return;
        }
        let Ok(ft) = entry.file_type() else { continue };
        // Never follow or delete symlinks / junctions.
        if ft.is_symlink() {
            continue;
        }
        let path = entry.path();
        if ft.is_dir() {
            collect_dir(&path, cutoff, out, p);
            if entry.metadata().is_ok_and(|m| old_enough(&m, cutoff)) {
                out.dirs.push(path);
            }
        } else if let Ok(meta) = entry.metadata() {
            if old_enough(&meta, cutoff) {
                let size = meta.len();
                out.bytes += size;
                p.add_items(1);
                p.add_bytes(size);
                out.files.push(FoundFile { path, size });
            }
        }
    }
}

pub fn scan_category(cat: &Category, elevated: bool, p: &Progress) -> CategoryScan {
    let mut out = CategoryScan { id: cat.id.clone(), ..Default::default() };
    for t in &cat.targets {
        if t.needs_admin() && !elevated {
            out.skipped_admin = true;
            continue;
        }
        if let Some(root) = t.root() {
            out.roots.push(root);
        }
        match t {
            Target::DirContents { dir, min_age_hours, .. } => {
                p.set_message(dir.display().to_string());
                collect_dir(dir, cutoff(*min_age_hours), &mut out, p);
            }
            Target::Files { dir, pattern, min_age_hours, .. } => {
                let cutoff = cutoff(*min_age_hours);
                let Ok(rd) = fs::read_dir(dir) else { continue };
                for e in rd.flatten() {
                    let name = e.file_name().to_string_lossy().into_owned();
                    if !wildcard_match(pattern, &name) {
                        continue;
                    }
                    if let Ok(meta) = e.metadata() {
                        if meta.is_file() && old_enough(&meta, cutoff) {
                            out.bytes += meta.len();
                            p.add_items(1);
                            p.add_bytes(meta.len());
                            out.files.push(FoundFile { path: e.path(), size: meta.len() });
                        }
                    }
                }
            }
            Target::File { path, .. } => {
                if let Ok(meta) = fs::symlink_metadata(path) {
                    if meta.is_file() {
                        out.bytes += meta.len();
                        out.files.push(FoundFile { path: path.clone(), size: meta.len() });
                    }
                }
            }
            Target::RecycleBin => out.recycle = recycle::query(),
        }
    }
    // collect_dir pushes children before parents, which is the order we need
    // to remove now-empty folders.
    out
}

pub fn scan(cats: &[Category], elevated: bool, p: &Progress) -> Vec<CategoryScan> {
    cats.par_iter().map(|c| scan_category(c, elevated, p)).collect()
}

#[derive(Debug, Default, Clone)]
pub struct CleanReport {
    pub freed: u64,
    pub deleted: u64,
    /// Files that could not be deleted (usually in use).
    pub failed: u64,
}

pub fn clean(scans: &[CategoryScan], p: &Progress) -> CleanReport {
    let total: u64 = scans.iter().map(|s| s.files.len() as u64).sum();
    p.set_total(total.max(1));
    let freed = AtomicU64::new(0);
    let deleted = AtomicU64::new(0);
    let failed = AtomicU64::new(0);
    let log = std::sync::Mutex::new(Vec::new());
    for s in scans {
        s.files.par_iter().for_each(|f| {
            if p.is_cancelled() {
                return;
            }
            match remove_junk_file(&f.path, &s.roots) {
                Ok(()) => {
                    freed.fetch_add(f.size, Relaxed);
                    deleted.fetch_add(1, Relaxed);
                    if let Ok(mut l) = log.lock() {
                        l.push(f.path.display().to_string());
                    }
                }
                Err(_) => {
                    failed.fetch_add(1, Relaxed);
                }
            }
            p.inc_done(1);
        });
        for d in &s.dirs {
            if crate::safety::junk_allowed(d, &s.roots) {
                let _ = fs::remove_dir(d); // only succeeds when empty
            }
        }
        if let Some((bytes, items)) = s.recycle {
            if !p.is_cancelled() && recycle::empty() {
                freed.fetch_add(bytes, Relaxed);
                deleted.fetch_add(items, Relaxed);
            }
        }
    }
    delete::log("junk", log.into_inner().unwrap_or_default().into_iter());
    CleanReport { freed: freed.into_inner(), deleted: deleted.into_inner(), failed: failed.into_inner() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::{Group, Title};

    fn category(dir: &Path) -> Category {
        Category {
            id: "t".into(),
            group: Group::System,
            title: Title::Text("t".into()),
            desc_key: "",
            default_on: true,
            targets: vec![Target::DirContents { dir: dir.to_path_buf(), min_age_hours: 0, admin: false }],
            note: None,
            running: false,
        }
    }

    #[test]
    fn scan_then_clean_removes_contents_but_keeps_root() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("cache");
        fs::create_dir_all(root.join("a/b")).unwrap();
        fs::write(root.join("x.tmp"), vec![0u8; 100]).unwrap();
        fs::write(root.join("a/b/y.tmp"), vec![0u8; 50]).unwrap();
        let p = Progress::new();
        let scans = scan(&[category(&root)], false, &p);
        assert_eq!(scans[0].bytes, 150);
        assert_eq!(scans[0].files.len(), 2);
        let r = clean(&scans, &p);
        assert_eq!(r.freed, 150);
        assert!(root.is_dir());
        assert!(!root.join("a").exists());
    }

    #[test]
    fn does_not_follow_junctions() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("cache");
        let precious = d.path().join("precious");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&precious).unwrap();
        fs::write(precious.join("keep.txt"), b"keep").unwrap();
        let st = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(root.join("link"))
            .arg(&precious)
            .output()
            .unwrap();
        assert!(st.status.success());
        let p = Progress::new();
        let scans = scan(&[category(&root)], false, &p);
        assert!(scans[0].files.is_empty());
        clean(&scans, &p);
        assert!(precious.join("keep.txt").exists());
    }

    #[test]
    fn respects_min_age() {
        let d = tempfile::tempdir().unwrap();
        fs::write(d.path().join("new.tmp"), b"x").unwrap();
        let mut c = category(d.path());
        c.targets = vec![Target::DirContents { dir: d.path().to_path_buf(), min_age_hours: 24, admin: false }];
        let scans = scan(&[c], false, &Progress::new());
        assert!(scans[0].files.is_empty());
    }
}
