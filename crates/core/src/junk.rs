//! Scanning and cleaning junk categories. What the scan finds is exactly what
//! the clean step deletes.

use crate::delete::{self, remove_junk_file_norm};
use crate::rules::{wildcard_match, Category, Target};
use crate::walker::{io_pool, long_path_wide, short_path_wide, visit_dir_wide};
use crate::{recycle, Progress};
use rayon::prelude::*;
use std::borrow::Borrow;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{SystemTime, UNIX_EPOCH};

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

fn cutoff_unix(min_age_hours: u64) -> Option<u64> {
    if min_age_hours == 0 {
        return None;
    }
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
    Some(now.saturating_sub(min_age_hours * 3600))
}

#[derive(Default)]
struct LocalOut {
    files: Vec<FoundFile>,
    dirs: Vec<PathBuf>,
    bytes: u64,
}

fn collect_dir_wide(dir_wide: &mut Vec<u16>, cutoff: Option<u64>, p: &Progress) -> LocalOut {
    let mut out = LocalOut::default();
    if p.is_cancelled() {
        return out;
    }
    let mut subdirs: Vec<(Vec<u16>, u64)> = Vec::new();
    let mut local_items = 0u64;
    let res = visit_dir_wide(dir_wide, |e, dw| {
        if e.link {
            return;
        }
        let newest = e.modified.max(e.created);
        if e.is_dir {
            subdirs.push((e.name_wide.to_vec(), newest));
        } else if cutoff.is_none_or(|c| newest <= c) {
            out.bytes += e.size;
            local_items += 1;
            out.files.push(FoundFile { path: short_path_wide(dw, Some(e.name_wide)), size: e.size });
        }
    });
    if res.is_err() {
        return out;
    }
    if local_items > 0 {
        p.add_items(local_items);
        p.add_bytes(out.bytes);
    }

    if subdirs.len() == 1 {
        let (sub, newest) = subdirs.pop().unwrap();
        let orig = dir_wide.len();
        if dir_wide.last() != Some(&(b'\\' as u16)) {
            dir_wide.push(b'\\' as u16);
        }
        dir_wide.extend_from_slice(&sub);
        let child_path = cutoff.is_none_or(|c| newest <= c).then(|| short_path_wide(dir_wide, None));
        let child = collect_dir_wide(dir_wide, cutoff, p);
        dir_wide.truncate(orig);
        out.bytes += child.bytes;
        out.files.extend(child.files);
        out.dirs.extend(child.dirs);
        if let Some(cp) = child_path {
            out.dirs.push(cp);
        }
    } else if !subdirs.is_empty() {
        let base = dir_wide.as_slice();
        let children: Vec<(Option<PathBuf>, LocalOut)> = subdirs
            .into_par_iter()
            .map(|(sub, newest)| {
                let mut child_wide = Vec::with_capacity(base.len() + 1 + sub.len());
                child_wide.extend_from_slice(base);
                if child_wide.last() != Some(&(b'\\' as u16)) {
                    child_wide.push(b'\\' as u16);
                }
                child_wide.extend_from_slice(&sub);
                let child_path = cutoff.is_none_or(|c| newest <= c).then(|| short_path_wide(&child_wide, None));
                (child_path, collect_dir_wide(&mut child_wide, cutoff, p))
            })
            .collect();
        for (child_path, child) in children {
            out.bytes += child.bytes;
            out.files.extend(child.files);
            out.dirs.extend(child.dirs);
            if let Some(cp) = child_path {
                out.dirs.push(cp);
            }
        }
    }
    out
}

pub fn scan_category(cat: &Category, elevated: bool, p: &Progress) -> CategoryScan {
    let mut out = CategoryScan { id: cat.id.clone(), ..Default::default() };
    for t in &cat.targets {
        if p.is_cancelled() {
            break;
        }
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
                let mut w = long_path_wide(dir);
                let sub = io_pool().install(|| collect_dir_wide(&mut w, cutoff_unix(*min_age_hours), p));
                out.bytes += sub.bytes;
                out.files.extend(sub.files);
                out.dirs.extend(sub.dirs);
            }
            Target::Files { dir, pattern, min_age_hours, .. } => {
                let cutoff = cutoff_unix(*min_age_hours);
                let mut w = long_path_wide(dir);
                let _ = visit_dir_wide(&mut w, |e, dw| {
                    if e.is_dir || e.link {
                        return;
                    }
                    let name = String::from_utf16_lossy(e.name_wide);
                    if !wildcard_match(pattern, &name) {
                        return;
                    }
                    if cutoff.is_none_or(|c| e.modified.max(e.created) <= c) {
                        out.bytes += e.size;
                        p.add_items(1);
                        p.add_bytes(e.size);
                        out.files.push(FoundFile { path: short_path_wide(dw, Some(e.name_wide)), size: e.size });
                    }
                });
            }
            Target::File { path, .. } => {
                if let Ok(meta) = fs::symlink_metadata(path) {
                    if !meta.file_type().is_symlink() && meta.is_file() {
                        let size = meta.len();
                        out.bytes += size;
                        p.add_items(1);
                        p.add_bytes(size);
                        out.files.push(FoundFile { path: path.clone(), size });
                    }
                }
            }
            Target::RecycleBin => out.recycle = recycle::query(),
        }
    }
    out
}

pub fn scan(cats: &[Category], elevated: bool, p: &Progress) -> Vec<CategoryScan> {
    io_pool().install(|| cats.par_iter().map(|c| scan_category(c, elevated, p)).collect())
}

#[derive(Debug, Default, Clone)]
pub struct CleanReport {
    pub freed: u64,
    pub deleted: u64,
    /// Files that could not be deleted (usually in use).
    pub failed: u64,
}

pub fn clean<S: Borrow<CategoryScan>>(scans: &[S], p: &Progress) -> CleanReport {
    let total: u64 = scans.iter().map(|s| s.borrow().files.len() as u64).sum();
    p.set_total(total.max(1));
    let freed = AtomicU64::new(0);
    let deleted = AtomicU64::new(0);
    let failed = AtomicU64::new(0);
    let mut log_lines: Vec<String> = Vec::new();
    for item in scans {
        if p.is_cancelled() {
            break;
        }
        let s = item.borrow();
        let norm_roots: Vec<String> = s.roots.iter().map(|r| crate::safety::norm(r)).collect();
        let cat_logs = s
            .files
            .par_iter()
            .fold(Vec::new, |mut local, f| {
                if p.is_cancelled() {
                    return local;
                }
                match remove_junk_file_norm(&f.path, &norm_roots) {
                    Ok(()) => {
                        freed.fetch_add(f.size, Relaxed);
                        deleted.fetch_add(1, Relaxed);
                        local.push(f.path.display().to_string());
                    }
                    Err(_) => {
                        failed.fetch_add(1, Relaxed);
                    }
                }
                p.inc_done(1);
                local
            })
            .reduce(Vec::new, |mut a, mut b| {
                a.append(&mut b);
                a
            });
        log_lines.extend(cat_logs);

        if p.is_cancelled() {
            break;
        }
        for d in &s.dirs {
            if p.is_cancelled() {
                break;
            }
            if crate::safety::junk_allowed_norm(d, &norm_roots) {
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
    delete::log("junk", log_lines.into_iter());
    CleanReport { freed: freed.into_inner(), deleted: deleted.into_inner(), failed: failed.into_inner() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::{Group, Title};
    use std::path::Path;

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
