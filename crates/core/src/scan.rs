//! Result types shared by the directory walker and the MFT reader.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Files at least this big are always listed individually.
pub const BIG_FILE: u64 = 256 * 1024;
/// The largest few files of every folder are listed even when small.
pub const KEEP_LARGEST: usize = 8;
pub const TOP_FILES: usize = 1000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScanMethod {
    /// Read the NTFS Master File Table directly (admin only).
    Mft,
    /// Parallel directory walk.
    Walker,
}

#[derive(Clone, Debug)]
pub struct FileItem {
    pub name: Box<str>,
    pub size: u64,
    /// Unix seconds.
    pub modified: u64,
}

#[derive(Clone, Debug, Default)]
pub struct DirNode {
    pub name: Box<str>,
    /// Total bytes below this folder.
    pub size: u64,
    /// Total files below this folder.
    pub file_count: u64,
    /// Sorted largest first.
    pub dirs: Vec<DirNode>,
    /// Sorted largest first. Small files are only counted in `other_*`.
    pub files: Vec<FileItem>,
    pub other_files: u64,
    pub other_size: u64,
    /// The folder could not be read (usually access denied).
    pub error: bool,
}

impl DirNode {
    pub fn new(name: impl Into<Box<str>>) -> Self {
        DirNode { name: name.into(), ..Default::default() }
    }

    /// Add this folder's own files; keeps big ones, aggregates the rest.
    pub fn add_files(&mut self, mut files: Vec<FileItem>) {
        files.sort_unstable_by_key(|f| Reverse(f.size));
        for (i, f) in files.into_iter().enumerate() {
            self.size += f.size;
            self.file_count += 1;
            if i < KEEP_LARGEST || f.size >= BIG_FILE {
                self.files.push(f);
            } else {
                self.other_files += 1;
                self.other_size += f.size;
            }
        }
    }

    /// Add child folders (already finished) and sort them.
    pub fn add_dirs(&mut self, mut dirs: Vec<DirNode>) {
        for d in &dirs {
            self.size += d.size;
            self.file_count += d.file_count;
        }
        dirs.sort_unstable_by_key(|d| Reverse(d.size));
        self.dirs = dirs;
    }

    pub fn dir_count(&self) -> u64 {
        self.dirs.iter().map(|d| 1 + d.dir_count()).sum()
    }
}

#[derive(Clone, Debug)]
pub struct TopFile {
    pub path: PathBuf,
    pub size: u64,
    pub modified: u64,
}

#[derive(Clone, Debug)]
pub struct ExtStat {
    pub ext: String,
    pub count: u64,
    pub bytes: u64,
}

#[derive(Clone, Debug)]
pub struct ScanResult {
    pub root_path: PathBuf,
    pub root: DirNode,
    pub total_dirs: u64,
    pub errors: u64,
    pub top_files: Vec<TopFile>,
    pub ext_stats: Vec<ExtStat>,
    pub elapsed: Duration,
    pub method: ScanMethod,
    pub cancelled: bool,
}

/// Lowercase extension without the dot ("" when none).
pub fn ext_of(name: &str) -> &str {
    match name.rfind('.') {
        Some(i) if i > 0 && i + 1 < name.len() && name.len() - i <= 12 => &name[i + 1..],
        _ => "",
    }
}

pub type ExtMap = HashMap<String, (u64, u64)>;

pub fn add_ext(map: &mut ExtMap, name: &str, size: u64) {
    let ext = ext_of(name);
    if let Some(e) = map.get_mut(ext) {
        e.0 += 1;
        e.1 += size;
    } else {
        map.insert(ext.to_lowercase(), (1, size));
    }
}

fn collect_top(node: &DirNode, path: &Path, heap: &mut BinaryHeap<Reverse<(u64, u64, PathBuf)>>) {
    for f in &node.files {
        if heap.len() < TOP_FILES {
            heap.push(Reverse((f.size, f.modified, path.join(&*f.name))));
        } else if heap.peek().is_some_and(|m| m.0 .0 < f.size) {
            heap.pop();
            heap.push(Reverse((f.size, f.modified, path.join(&*f.name))));
        }
    }
    for d in &node.dirs {
        collect_top(d, &path.join(&*d.name), heap);
    }
}

pub fn finish(
    root_path: PathBuf,
    root: DirNode,
    ext: ExtMap,
    errors: u64,
    elapsed: Duration,
    method: ScanMethod,
    cancelled: bool,
) -> ScanResult {
    let mut heap = BinaryHeap::new();
    collect_top(&root, &root_path, &mut heap);
    let mut top_files: Vec<TopFile> = heap
        .into_iter()
        .map(|Reverse((size, modified, path))| TopFile { path, size, modified })
        .collect();
    top_files.sort_unstable_by_key(|f| Reverse(f.size));
    // Merge case variants of the same extension.
    let mut merged: ExtMap = HashMap::new();
    for (k, (c, b)) in ext {
        let e = merged.entry(k.to_lowercase()).or_default();
        e.0 += c;
        e.1 += b;
    }
    let mut ext_stats: Vec<ExtStat> =
        merged.into_iter().map(|(ext, (count, bytes))| ExtStat { ext, count, bytes }).collect();
    ext_stats.sort_unstable_by_key(|e| Reverse(e.bytes));
    let total_dirs = root.dir_count();
    ScanResult { root_path, root, total_dirs, errors, top_files, ext_stats, elapsed, method, cancelled }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extensions() {
        assert_eq!(ext_of("a.TXT"), "TXT");
        assert_eq!(ext_of(".gitignore"), "");
        assert_eq!(ext_of("noext"), "");
        assert_eq!(ext_of("archive.tar.gz"), "gz");
    }

    #[test]
    fn small_files_are_aggregated() {
        let mut n = DirNode::new("x");
        let files = (0..20).map(|i| FileItem { name: format!("{i}").into(), size: i, modified: 0 }).collect();
        n.add_files(files);
        assert_eq!(n.files.len(), KEEP_LARGEST);
        assert_eq!(n.file_count, 20);
        assert_eq!(n.size, (0..20).sum::<u64>());
        assert_eq!(n.files[0].size, 19);
    }
}
