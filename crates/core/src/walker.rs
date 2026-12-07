//! Parallel directory walk using FindFirstFileExW with large fetch, which
//! returns names, sizes and times in a single call per folder.

use crate::scan::{
    self, add_ext_key, merge_ext, DirEntry, DirFiles, ExtKey, ExtMap, FileItem, ScanMethod, ScanResult, ScanTree,
    TopFile, DIR_FLAG_ERROR, TOP_FILES,
};
use crate::win::{filetime_to_unix, wide};
use crate::Progress;
use rayon::prelude::*;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, VecDeque};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;
use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW, FindNextFileW, GetCompressedFileSizeW,
    FILE_ATTRIBUTE_COMPRESSED, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
    FILE_ATTRIBUTE_RECALL_ON_OPEN, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_SPARSE_FILE,
    FIND_FIRST_EX_LARGE_FETCH, WIN32_FIND_DATAW,
};

pub const CLOUD_ATTRS: u32 = FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;

#[derive(Debug, Clone)]
pub struct Entry {
    pub name: String,
    pub is_dir: bool,
    /// Logical size.
    pub size: u64,
    /// Bytes actually stored on this disk (0 for cloud-only files, less for
    /// compressed / sparse files).
    pub disk_size: u64,
    /// Unix seconds.
    pub modified: u64,
    /// Symlink / junction / mount point: never followed.
    pub link: bool,
    /// OneDrive-style placeholder: reading it would trigger a download.
    pub cloud: bool,
}

/// Zero-allocation entry yielded by `visit_dir_wide`.
pub struct WideEntry<'a> {
    pub name_wide: &'a [u16],
    pub is_dir: bool,
    pub size: u64,
    pub attrs: u32,
    pub modified: u64,
    pub created: u64,
    pub link: bool,
    pub cloud: bool,
}

struct FindHandle(HANDLE);
impl Drop for FindHandle {
    fn drop(&mut self) {
        unsafe { FindClose(self.0); }
    }
}

pub fn compressed_size_wide(dir_wide: &mut Vec<u16>, name_wide: &[u16]) -> Option<u64> {
    let orig = dir_wide.len();
    if dir_wide.last() != Some(&(b'\\' as u16)) {
        dir_wide.push(b'\\' as u16);
    }
    dir_wide.extend_from_slice(name_wide);
    dir_wide.push(0);
    let mut high = 0u32;
    let low = unsafe { GetCompressedFileSizeW(dir_wide.as_ptr(), &mut high) };
    dir_wide.truncate(orig);
    if low == u32::MAX && io::Error::last_os_error().raw_os_error() != Some(0) {
        return None;
    }
    Some((high as u64) << 32 | low as u64)
}

/// `\\?\` form as UTF-16 (no trailing NUL) so paths longer than 260 characters work.
pub fn long_path_wide(p: &Path) -> Vec<u16> {
    let mut raw: Vec<u16> = p.as_os_str().encode_wide().map(|u| if u == b'/' as u16 { b'\\' as u16 } else { u }).collect();
    if raw.starts_with(&[0x5C, 0x5C, 0x3F, 0x5C]) {
        raw
    } else if raw.starts_with(&[0x5C, 0x5C]) {
        let mut out = Vec::with_capacity(8 + raw.len());
        for c in r"\\?\UNC\".encode_utf16() {
            out.push(c);
        }
        out.extend_from_slice(&raw[2..]);
        out
    } else {
        let mut out = Vec::with_capacity(4 + raw.len());
        for c in r"\\?\".encode_utf16() {
            out.push(c);
        }
        out.append(&mut raw);
        out
    }
}

/// `\\?\` form so paths longer than 260 characters work.
pub fn long_path(p: &Path) -> String {
    let s = p.to_string_lossy();
    let owned;
    let s = if s.contains('/') {
        owned = s.replace('/', "\\");
        owned.as_str()
    } else {
        s.as_ref()
    };
    if s.starts_with(r"\\?\") {
        s.to_owned()
    } else if let Some(unc) = s.strip_prefix(r"\\") {
        format!(r"\\?\UNC\{unc}")
    } else {
        format!(r"\\?\{s}")
    }
}

/// Plain form for display and for std APIs.
pub fn short_path(s: &str) -> PathBuf {
    if let Some(unc) = s.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{unc}"))
    } else {
        PathBuf::from(s.strip_prefix(r"\\?\").unwrap_or(s))
    }
}

/// Convert a `\\?\` UTF-16 directory buffer + child wide name into a plain `PathBuf`.
pub fn short_path_wide(dir_wide: &[u16], name_wide: Option<&[u16]>) -> PathBuf {
    let len = dir_wide.len() + name_wide.map_or(0, |n| n.len() + 1);
    let mut full = Vec::with_capacity(len);
    full.extend_from_slice(dir_wide);
    if let Some(n) = name_wide {
        if full.last() != Some(&(b'\\' as u16)) {
            full.push(b'\\' as u16);
        }
        full.extend_from_slice(n);
    }
    let unc_prefix: [u16; 8] = [0x5C, 0x5C, 0x3F, 0x5C, 0x55, 0x4E, 0x43, 0x5C]; // \\?\UNC\
    let long_prefix: [u16; 4] = [0x5C, 0x5C, 0x3F, 0x5C]; // \\?\
    let s = if full.starts_with(&unc_prefix) {
        let mut unc = String::with_capacity(2 + full.len() - 8);
        unc.push_str(r"\\");
        unc.push_str(&String::from_utf16_lossy(&full[8..]));
        unc
    } else if full.starts_with(&long_prefix) {
        String::from_utf16_lossy(&full[4..])
    } else {
        String::from_utf16_lossy(&full)
    };
    PathBuf::from(s)
}

pub fn join(dir: &str, name: &str) -> String {
    if dir.ends_with('\\') {
        format!("{dir}{name}")
    } else {
        format!("{dir}\\{name}")
    }
}

/// Visit one folder without allocating per-entry `String`s.
/// `dir_wide` should be a `\\?\` UTF-16 path without trailing NUL.
pub fn visit_dir_wide<F>(dir_wide: &mut Vec<u16>, mut f: F) -> io::Result<()>
where
    F: FnMut(WideEntry<'_>, &mut Vec<u16>),
{
    let orig = dir_wide.len();
    if dir_wide.last() != Some(&(b'\\' as u16)) {
        dir_wide.push(b'\\' as u16);
    }
    dir_wide.push(b'*' as u16);
    dir_wide.push(0);

    let mut data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
    let h = unsafe {
        FindFirstFileExW(
            dir_wide.as_ptr(),
            FindExInfoBasic,
            &mut data as *mut _ as *mut _,
            FindExSearchNameMatch,
            std::ptr::null(),
            FIND_FIRST_EX_LARGE_FETCH,
        )
    };
    dir_wide.truncate(orig);
    if h == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let _guard = FindHandle(h);
    loop {
        let len = data.cFileName.iter().position(|&c| c == 0).unwrap_or(data.cFileName.len());
        let name_wide = &data.cFileName[..len];
        if name_wide != [0x2E] && name_wide != [0x2E, 0x2E] {
            let attrs = data.dwFileAttributes;
            let reparse = attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0;
            // dwReserved0 holds the reparse tag. Name surrogates are symlinks,
            // junctions and mount points; cloud placeholders are not.
            let link = reparse && data.dwReserved0 & 0x2000_0000 != 0;
            let ft_m = (data.ftLastWriteTime.dwHighDateTime as u64) << 32 | data.ftLastWriteTime.dwLowDateTime as u64;
            let ft_c = (data.ftCreationTime.dwHighDateTime as u64) << 32 | data.ftCreationTime.dwLowDateTime as u64;
            let is_dir = attrs & FILE_ATTRIBUTE_DIRECTORY != 0;
            let size = (data.nFileSizeHigh as u64) << 32 | data.nFileSizeLow as u64;
            let cloud = attrs & CLOUD_ATTRS != 0;
            f(
                WideEntry {
                    name_wide,
                    is_dir,
                    size,
                    attrs,
                    modified: filetime_to_unix(ft_m),
                    created: filetime_to_unix(ft_c),
                    link,
                    cloud,
                },
                dir_wide,
            );
        }
        if unsafe { FindNextFileW(h, &mut data) } == 0 {
            break;
        }
    }
    Ok(())
}

/// List one folder. `dir` should be a `\\?\` path.
pub fn list_dir(dir: &str) -> io::Result<Vec<Entry>> {
    let mut dir_wide = wide(dir);
    if dir_wide.last() == Some(&0) {
        dir_wide.pop();
    }
    let mut out = Vec::new();
    visit_dir_wide(&mut dir_wide, |e, dw| {
        let disk_size = if e.is_dir || e.cloud {
            0
        } else if e.attrs & (FILE_ATTRIBUTE_SPARSE_FILE | FILE_ATTRIBUTE_COMPRESSED) != 0 {
            compressed_size_wide(dw, e.name_wide).unwrap_or(e.size)
        } else {
            e.size
        };
        out.push(Entry {
            name: String::from_utf16_lossy(e.name_wide),
            is_dir: e.is_dir,
            size: e.size,
            disk_size,
            modified: e.modified,
            link: e.link,
            cloud: e.cloud,
        });
    })?;
    Ok(out)
}

/// List direct files of one folder on demand (used when expanding a folder in the UI).
pub fn list_dir_files(path: &Path) -> io::Result<DirFiles> {
    let mut dir_wide = long_path_wide(path);
    let mut files = Vec::new();
    visit_dir_wide(&mut dir_wide, |e, dw| {
        if e.is_dir {
            return;
        }
        let disk_size = if e.cloud {
            0
        } else if e.attrs & (FILE_ATTRIBUTE_SPARSE_FILE | FILE_ATTRIBUTE_COMPRESSED) != 0 {
            compressed_size_wide(dw, e.name_wide).unwrap_or(e.size)
        } else {
            e.size
        };
        files.push(FileItem {
            name: String::from_utf16_lossy(e.name_wide).into_boxed_str(),
            size: disk_size,
            modified: e.modified,
        });
    })?;
    Ok(DirFiles::from_files(files))
}

/// Cached thread pool sized for I/O: SSDs serve many outstanding requests at once.
pub fn io_pool() -> &'static rayon::ThreadPool {
    static POOL: OnceLock<rayon::ThreadPool> = OnceLock::new();
    POOL.get_or_init(|| {
        let n = std::thread::available_parallelism().map_or(4, |n| n.get());
        rayon::ThreadPoolBuilder::new()
            .num_threads(n.clamp(4, 6))
            .stack_size(512 << 10)
            .build()
            .expect("io thread pool")
    })
}

/// Cached thread pool sized for CPU-bound work (MFT parsing, hashing).
pub fn cpu_pool() -> &'static rayon::ThreadPool {
    static POOL: OnceLock<rayon::ThreadPool> = OnceLock::new();
    POOL.get_or_init(|| {
        let n = std::thread::available_parallelism().map_or(4, |n| n.get());
        rayon::ThreadPoolBuilder::new()
            .num_threads(n.clamp(2, 8))
            .stack_size(512 << 10)
            .build()
            .expect("cpu thread pool")
    })
}

/// Return unused free pages from the MSVC CRT heap back to Windows.
pub fn trim_heap() {
    extern "C" {
        fn _heapmin() -> i32;
    }
    unsafe {
        let _ = _heapmin();
    }
}

struct ThreadAcc {
    ext: ExtMap,
    top: BinaryHeap<Reverse<(u64, u64, PathBuf)>>,
}

impl Default for ThreadAcc {
    fn default() -> Self {
        Self { ext: ExtMap::default(), top: BinaryHeap::new() }
    }
}

struct Ctx<'a> {
    p: &'a Progress,
    errors: AtomicU64,
    dirs: AtomicU64,
    top_threshold: AtomicU64,
    slots: Vec<Mutex<ThreadAcc>>,
}

struct TempDir {
    name: Box<str>,
    size: u64,
    file_count: u32,
    own_files: u32,
    error: bool,
    dirs: Vec<TempDir>,
}

fn scan_dir(dir_wide: &mut Vec<u16>, name: Box<str>, ctx: &Ctx) -> TempDir {
    let mut node = TempDir { name, size: 0, file_count: 0, own_files: 0, error: false, dirs: Vec::new() };
    if ctx.p.is_cancelled() {
        return node;
    }
    let mut subdirs: Vec<Vec<u16>> = Vec::new();
    let mut own_bytes = 0u64;
    let mut own_files = 0u32;
    let slot_idx = io_pool().current_thread_index().unwrap_or(0) % ctx.slots.len();

    let res = {
        let mut acc = ctx.slots[slot_idx].lock().unwrap();
        let mut thresh = ctx.top_threshold.load(Relaxed);
        let r = visit_dir_wide(dir_wide, |e, dw| {
            if e.is_dir {
                if !e.link {
                    subdirs.push(e.name_wide.to_vec());
                }
            } else {
                let disk_size = if e.cloud {
                    0
                } else if e.attrs & (FILE_ATTRIBUTE_SPARSE_FILE | FILE_ATTRIBUTE_COMPRESSED) != 0 {
                    compressed_size_wide(dw, e.name_wide).unwrap_or(e.size)
                } else {
                    e.size
                };
                own_bytes = own_bytes.saturating_add(disk_size);
                own_files = own_files.saturating_add(1);
                add_ext_key(&mut acc.ext, ExtKey::from_utf16(e.name_wide), disk_size);
                if disk_size > thresh || acc.top.len() < TOP_FILES {
                    let item = (disk_size, e.modified, short_path_wide(dw, Some(e.name_wide)));
                    if acc.top.len() < TOP_FILES {
                        acc.top.push(Reverse(item));
                    } else if acc.top.peek().is_some_and(|m| m.0 .0 < item.0) {
                        acc.top.pop();
                        acc.top.push(Reverse(item));
                    }
                    if acc.top.len() >= TOP_FILES {
                        if let Some(min_sz) = acc.top.peek().map(|m| m.0 .0) {
                            thresh = thresh.max(min_sz);
                        }
                    }
                }
            }
        });
        if acc.top.len() >= TOP_FILES {
            let _ = ctx.top_threshold.fetch_max(thresh, Relaxed);
        }
        r
    };

    if res.is_err() {
        ctx.errors.fetch_add(1, Relaxed);
        node.error = true;
        return node;
    }

    if ctx.dirs.fetch_add(1, Relaxed) % 512 == 0 {
        ctx.p.set_message(short_path_wide(dir_wide, None).display().to_string());
    }
    ctx.p.add_items(own_files as u64);
    ctx.p.add_bytes(own_bytes);

    node.own_files = own_files;
    node.size = own_bytes;
    node.file_count = own_files;

    if subdirs.len() == 1 {
        let sub = subdirs.pop().unwrap();
        let child_name = String::from_utf16_lossy(&sub).into_boxed_str();
        let orig = dir_wide.len();
        if dir_wide.last() != Some(&(b'\\' as u16)) {
            dir_wide.push(b'\\' as u16);
        }
        dir_wide.extend_from_slice(&sub);
        let child = scan_dir(dir_wide, child_name, ctx);
        dir_wide.truncate(orig);
        node.size = node.size.saturating_add(child.size);
        node.file_count = node.file_count.saturating_add(child.file_count);
        node.dirs.push(child);
    } else if !subdirs.is_empty() {
        let base_wide = dir_wide.as_slice();
        let children: Vec<TempDir> = subdirs
            .into_par_iter()
            .map(|sub| {
                let child_name = String::from_utf16_lossy(&sub).into_boxed_str();
                let mut child_wide = Vec::with_capacity(base_wide.len() + 1 + sub.len());
                child_wide.extend_from_slice(base_wide);
                if child_wide.last() != Some(&(b'\\' as u16)) {
                    child_wide.push(b'\\' as u16);
                }
                child_wide.extend_from_slice(&sub);
                scan_dir(&mut child_wide, child_name, ctx)
            })
            .collect();
        for c in &children {
            node.size = node.size.saturating_add(c.size);
            node.file_count = node.file_count.saturating_add(c.file_count);
        }
        node.dirs = children;
    }

    node
}

fn flatten_tree(root: TempDir) -> ScanTree {
    let mut tree = ScanTree::default();
    let mut queue: VecDeque<TempDir> = VecDeque::new();
    let push_name = |names: &mut Vec<u8>, s: &str| -> (u32, u16) {
        let off = names.len() as u32;
        let bytes = s.as_bytes();
        let len = bytes.len().min(u16::MAX as usize);
        names.extend_from_slice(&bytes[..len]);
        (off, len as u16)
    };
    let (off, len) = push_name(&mut tree.names, &root.name);
    tree.dirs.push(DirEntry {
        size: root.size,
        name_off: off,
        first_child: 0,
        child_count: root.dirs.len() as u32,
        file_count: root.file_count,
        own_files: root.own_files,
        name_len: len,
        flags: if root.error { DIR_FLAG_ERROR } else { 0 },
    });
    queue.push_back(root);
    let mut head = 0usize;
    while let Some(mut cur) = queue.pop_front() {
        cur.dirs.sort_unstable_by_key(|d| Reverse(d.size));
        let first_child = tree.dirs.len() as u32;
        tree.dirs[head].first_child = first_child;
        tree.dirs[head].child_count = cur.dirs.len() as u32;
        for child in cur.dirs {
            let (off, len) = push_name(&mut tree.names, &child.name);
            tree.dirs.push(DirEntry {
                size: child.size,
                name_off: off,
                first_child: 0,
                child_count: child.dirs.len() as u32,
                file_count: child.file_count,
                own_files: child.own_files,
                name_len: len,
                flags: if child.error { DIR_FLAG_ERROR } else { 0 },
            });
            queue.push_back(child);
        }
        head += 1;
    }
    tree
}

/// Scan a folder or a whole drive (e.g. `C:\`).
pub fn scan(root: &Path, p: &Progress) -> ScanResult {
    let start = Instant::now();
    let pool = io_pool();
    let n_slots = pool.current_num_threads() + 1;
    let slots = (0..n_slots).map(|_| Mutex::new(ThreadAcc::default())).collect();
    let ctx = Ctx { p, errors: AtomicU64::new(0), dirs: AtomicU64::new(0), top_threshold: AtomicU64::new(0), slots };
    let display = root.to_string_lossy().into_owned();
    let mut root_wide = long_path_wide(root);
    let temp_root = pool.install(|| scan_dir(&mut root_wide, display.into(), &ctx));
    let mut tree = flatten_tree(temp_root);
    tree.shrink_to_fit();

    let mut ext = ExtMap::default();
    let mut top_heap: BinaryHeap<Reverse<(u64, u64, PathBuf)>> = BinaryHeap::new();
    for slot in ctx.slots {
        let acc = slot.into_inner().unwrap();
        merge_ext(&mut ext, acc.ext);
        for Reverse(item) in acc.top {
            if top_heap.len() < TOP_FILES {
                top_heap.push(Reverse(item));
            } else if top_heap.peek().is_some_and(|m| m.0 .0 < item.0) {
                top_heap.pop();
                top_heap.push(Reverse(item));
            }
        }
    }
    let top_files: Vec<TopFile> =
        top_heap.into_iter().map(|Reverse((size, modified, path))| TopFile { path, size, modified }).collect();

    let res = scan::finish(
        root.to_path_buf(),
        tree,
        ext,
        top_files,
        ctx.errors.into_inner(),
        start.elapsed(),
        ScanMethod::Walker,
        p.is_cancelled(),
    );
    trim_heap();
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn scans_tree_and_skips_junctions() {
        let d = tempfile::tempdir().unwrap();
        let r = d.path().join("root");
        fs::create_dir_all(r.join("a/b")).unwrap();
        fs::write(r.join("one.bin"), vec![0u8; 1000]).unwrap();
        fs::write(r.join("a/b/two.txt"), vec![0u8; 500]).unwrap();
        // A junction back to the root would loop forever if followed.
        let st = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(r.join("a").join("loop"))
            .arg(&r)
            .output()
            .unwrap();
        assert!(st.status.success());
        let res = scan(&r, &Progress::new());
        assert_eq!(res.total_size(), 1500);
        assert_eq!(res.total_files(), 2);
        let first_child = res.tree.children(0).next().unwrap();
        assert_eq!(res.tree.name(first_child), "a");
        assert_eq!(res.top_files[0].path, r.join("one.bin"));
        assert!(res.ext_stats.iter().any(|e| e.ext == "bin" && e.bytes == 1000));
    }

    #[test]
    fn scans_tree_and_lists_dir_files() {
        let d = tempfile::tempdir().unwrap();
        let r = d.path().join("root");
        fs::create_dir_all(r.join("a/b")).unwrap();
        fs::create_dir_all(r.join("small")).unwrap();
        fs::write(r.join("one.bin"), vec![0u8; 1000]).unwrap();
        fs::write(r.join("a/b/two.TXT"), vec![0u8; 500]).unwrap();
        fs::write(r.join("a/b/three.txt"), vec![0u8; 250]).unwrap();
        fs::write(r.join("small/tiny.log"), vec![0u8; 50]).unwrap();

        let res = scan(&r, &Progress::new());
        assert_eq!(res.total_size(), 1800);
        assert_eq!(res.total_files(), 4);
        assert_eq!(res.total_dirs, 3);
        let c0 = res.tree.children(0).next().unwrap();
        assert_eq!(res.tree.name(c0), "a");
        assert_eq!(res.tree.dir(c0).size, 750);
        assert_eq!(res.top_files[0].path, r.join("one.bin"));
        assert!(res.ext_stats.iter().any(|e| e.ext == "txt" && e.count == 2 && e.bytes == 750));

        let df = list_dir_files(&r.join("a/b")).unwrap();
        assert_eq!(df.files.len(), 2);
        assert_eq!(df.files[0].size, 500);
    }

    #[test]
    fn long_paths() {
        assert_eq!(long_path(Path::new(r"C:\x")), r"\\?\C:\x");
        assert_eq!(short_path(r"\\?\C:\x"), PathBuf::from(r"C:\x"));
        assert_eq!(join(r"\\?\C:\", "a"), r"\\?\C:\a");
        let w = long_path_wide(Path::new(r"C:\x"));
        assert_eq!(short_path_wide(&w, Some(&wide("a")[..1])), PathBuf::from(r"C:\x\a"));
    }
}
