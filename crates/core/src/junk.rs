//! Scanning and cleaning junk categories. What the scan finds is exactly what
//! the clean step deletes.

use crate::delete::{self, remove_junk_file_norm};
use crate::rules::{wildcard_match, Category, Target};
use crate::walker::{io_pool, long_path_wide, short_path_wide, visit_dir_wide};
use crate::{recycle, Progress};
use rayon::prelude::*;
use std::borrow::Borrow;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug)]
pub struct JunkFileRec {
    pub size: u64,
    pub dir_idx: u32,
    pub name_off: u32,
    pub name_len: u16,
}

#[derive(Clone, Debug, Default)]
pub struct CategoryScan {
    pub id: String,
    pub dir_paths: Vec<Box<str>>,
    pub name_buf: Vec<u8>,
    pub file_recs: Vec<JunkFileRec>,
    /// Sub-folders that may be empty after cleaning, deepest first.
    pub empty_dirs: Vec<Box<str>>,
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
        self.file_recs.len() as u64 + self.recycle.map_or(0, |r| r.1)
    }
    pub fn file_count(&self) -> usize {
        self.file_recs.len()
    }
    fn file_name(&self, r: &JunkFileRec) -> &str {
        let s = r.name_off as usize;
        std::str::from_utf8(&self.name_buf[s..s + r.name_len as usize]).unwrap_or("")
    }
    fn merge(&mut self, child: LocalOut) {
        let dir_base = self.dir_paths.len() as u32;
        let name_base = self.name_buf.len() as u32;
        self.dir_paths.extend(child.dir_paths);
        self.name_buf.extend_from_slice(&child.name_buf);
        for mut r in child.file_recs {
            r.dir_idx += dir_base;
            r.name_off += name_base;
            self.file_recs.push(r);
        }
        self.empty_dirs.extend(child.empty_dirs);
        self.bytes += child.bytes;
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
    dir_paths: Vec<Box<str>>,
    name_buf: Vec<u8>,
    file_recs: Vec<JunkFileRec>,
    empty_dirs: Vec<Box<str>>,
    bytes: u64,
}

impl LocalOut {
    fn merge(&mut self, child: LocalOut) {
        let dir_base = self.dir_paths.len() as u32;
        let name_base = self.name_buf.len() as u32;
        self.dir_paths.extend(child.dir_paths);
        self.name_buf.extend_from_slice(&child.name_buf);
        for mut r in child.file_recs {
            r.dir_idx += dir_base;
            r.name_off += name_base;
            self.file_recs.push(r);
        }
        self.empty_dirs.extend(child.empty_dirs);
        self.bytes += child.bytes;
    }
}

fn collect_dir_wide(dir_wide: &mut Vec<u16>, cutoff: Option<u64>, p: &Progress) -> LocalOut {
    let mut out = LocalOut::default();
    if p.is_cancelled() {
        return out;
    }
    let mut subdirs: Vec<(Vec<u16>, u64)> = Vec::new();
    let mut local_items = 0u64;
    let mut dir_idx: Option<u32> = None;
    let res = visit_dir_wide(dir_wide, |e, dw| {
        if e.link {
            return;
        }
        let newest = e.modified.max(e.created);
        if e.is_dir {
            subdirs.push((e.name_wide.to_vec(), newest));
        } else if cutoff.is_none_or(|c| newest <= c) {
            let d_idx = match dir_idx {
                Some(i) => i,
                None => {
                    let i = out.dir_paths.len() as u32;
                    out.dir_paths.push(short_path_wide(dw, None).to_string_lossy().into_owned().into_boxed_str());
                    dir_idx = Some(i);
                    i
                }
            };
            let name = String::from_utf16_lossy(e.name_wide);
            let bytes = name.as_bytes();
            let len = bytes.len().min(u16::MAX as usize);
            let off = out.name_buf.len() as u32;
            out.name_buf.extend_from_slice(&bytes[..len]);
            out.file_recs.push(JunkFileRec { size: e.size, dir_idx: d_idx, name_off: off, name_len: len as u16 });
            out.bytes += e.size;
            local_items += 1;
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
        let child_path = cutoff
            .is_none_or(|c| newest <= c)
            .then(|| short_path_wide(dir_wide, None).to_string_lossy().into_owned().into_boxed_str());
        let child = collect_dir_wide(dir_wide, cutoff, p);
        dir_wide.truncate(orig);
        out.merge(child);
        if let Some(cp) = child_path {
            out.empty_dirs.push(cp);
        }
    } else if !subdirs.is_empty() {
        let base = dir_wide.as_slice();
        let children: Vec<(Option<Box<str>>, LocalOut)> = subdirs
            .into_par_iter()
            .map(|(sub, newest)| {
                let mut child_wide = Vec::with_capacity(base.len() + 1 + sub.len());
                child_wide.extend_from_slice(base);
                if child_wide.last() != Some(&(b'\\' as u16)) {
                    child_wide.push(b'\\' as u16);
                }
                child_wide.extend_from_slice(&sub);
                let child_path = cutoff
                    .is_none_or(|c| newest <= c)
                    .then(|| short_path_wide(&child_wide, None).to_string_lossy().into_owned().into_boxed_str());
                (child_path, collect_dir_wide(&mut child_wide, cutoff, p))
            })
            .collect();
        for (child_path, child) in children {
            out.merge(child);
            if let Some(cp) = child_path {
                out.empty_dirs.push(cp);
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
                out.merge(sub);
            }
            Target::Files { dir, pattern, min_age_hours, .. } => {
                let cutoff = cutoff_unix(*min_age_hours);
                let mut w = long_path_wide(dir);
                let mut local = LocalOut::default();
                let mut dir_idx: Option<u32> = None;
                let _ = visit_dir_wide(&mut w, |e, dw| {
                    if e.is_dir || e.link {
                        return;
                    }
                    let name = String::from_utf16_lossy(e.name_wide);
                    if !wildcard_match(pattern, &name) {
                        return;
                    }
                    if cutoff.is_none_or(|c| e.modified.max(e.created) <= c) {
                        let d_idx = match dir_idx {
                            Some(i) => i,
                            None => {
                                let i = local.dir_paths.len() as u32;
                                local.dir_paths.push(short_path_wide(dw, None).to_string_lossy().into_owned().into_boxed_str());
                                dir_idx = Some(i);
                                i
                            }
                        };
                        let bytes = name.as_bytes();
                        let len = bytes.len().min(u16::MAX as usize);
                        let off = local.name_buf.len() as u32;
                        local.name_buf.extend_from_slice(&bytes[..len]);
                        local.file_recs.push(JunkFileRec {
                            size: e.size,
                            dir_idx: d_idx,
                            name_off: off,
                            name_len: len as u16,
                        });
                        local.bytes += e.size;
                        p.add_items(1);
                        p.add_bytes(e.size);
                    }
                });
                out.merge(local);
            }
            Target::File { path, .. } => {
                if let Ok(meta) = fs::symlink_metadata(path) {
                    if !meta.file_type().is_symlink() && meta.is_file() {
                        let size = meta.len();
                        let dir_s = path.parent().map(|pr| pr.to_string_lossy().into_owned()).unwrap_or_default();
                        let fname = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        let mut local = LocalOut::default();
                        local.dir_paths.push(dir_s.into_boxed_str());
                        let bytes = fname.as_bytes();
                        let len = bytes.len().min(u16::MAX as usize);
                        local.name_buf.extend_from_slice(&bytes[..len]);
                        local.file_recs.push(JunkFileRec { size, dir_idx: 0, name_off: 0, name_len: len as u16 });
                        local.bytes = size;
                        p.add_items(1);
                        p.add_bytes(size);
                        out.merge(local);
                    }
                }
            }
            Target::RecycleBin => out.recycle = recycle::query(),
        }
    }
    out.dir_paths.shrink_to_fit();
    out.name_buf.shrink_to_fit();
    out.file_recs.shrink_to_fit();
    out.empty_dirs.shrink_to_fit();
    out
}

pub fn scan(cats: &[Category], elevated: bool, p: &Progress) -> Vec<CategoryScan> {
    let out = io_pool().install(|| cats.par_iter().map(|c| scan_category(c, elevated, p)).collect());
    crate::walker::trim_heap();
    out
}

#[derive(Debug, Default, Clone)]
pub struct CleanReport {
    pub freed: u64,
    pub deleted: u64,
    /// Files that could not be deleted (usually in use).
    pub failed: u64,
}

pub fn clean<S: Borrow<CategoryScan>>(scans: &[S], p: &Progress) -> CleanReport {
    let total: u64 = scans.iter().map(|s| s.borrow().file_count() as u64).sum();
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
        let (_, cat_logs) = s
            .file_recs
            .par_iter()
            .fold(
                || (PathBuf::with_capacity(260), Vec::<String>::new()),
                |(mut path_buf, mut local), rec| {
                    if p.is_cancelled() {
                        return (path_buf, local);
                    }
                    path_buf.clear();
                    path_buf.push(&*s.dir_paths[rec.dir_idx as usize]);
                    path_buf.push(s.file_name(rec));
                    match remove_junk_file_norm(&path_buf, &norm_roots) {
                        Ok(()) => {
                            freed.fetch_add(rec.size, Relaxed);
                            deleted.fetch_add(1, Relaxed);
                            local.push(path_buf.display().to_string());
                        }
                        Err(_) => {
                            failed.fetch_add(1, Relaxed);
                        }
                    }
                    p.inc_done(1);
                    (path_buf, local)
                },
            )
            .reduce(
                || (PathBuf::new(), Vec::new()),
                |(_, mut a), (_, mut b)| {
                    a.append(&mut b);
                    (PathBuf::new(), a)
                },
            );
        log_lines.extend(cat_logs);

        if p.is_cancelled() {
            break;
        }
        for d in &s.empty_dirs {
            if p.is_cancelled() {
                break;
            }
            let dp = Path::new(&**d);
            if crate::safety::junk_allowed_norm(dp, &norm_roots) {
                let _ = fs::remove_dir(dp); // only succeeds when empty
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
        assert_eq!(scans[0].file_count(), 2);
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
        assert_eq!(scans[0].file_count(), 0);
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
        assert_eq!(scans[0].file_count(), 0);
    }
}
