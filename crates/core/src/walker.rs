//! Parallel directory walk using FindFirstFileExW with large fetch, which
//! returns names, sizes and times in a single call per folder.

use crate::scan::{self, add_ext, DirNode, ExtMap, FileItem, ScanMethod, ScanResult};
use crate::win::{filetime_to_unix, from_wide, wide};
use crate::Progress;
use rayon::prelude::*;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::Mutex;
use std::time::Instant;
use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows_sys::Win32::Storage::FileSystem::{
    FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW, FindNextFileW, GetCompressedFileSizeW,
    FILE_ATTRIBUTE_COMPRESSED, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
    FILE_ATTRIBUTE_RECALL_ON_OPEN, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_SPARSE_FILE,
    FIND_FIRST_EX_LARGE_FETCH, WIN32_FIND_DATAW,
};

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

const CLOUD_ATTRS: u32 = FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;

fn compressed_size(path: &str) -> Option<u64> {
    let w = wide(path);
    let mut high = 0u32;
    let low = unsafe { GetCompressedFileSizeW(w.as_ptr(), &mut high) };
    if low == u32::MAX && io::Error::last_os_error().raw_os_error() != Some(0) {
        return None;
    }
    Some((high as u64) << 32 | low as u64)
}

/// `\\?\` form so paths longer than 260 characters work.
pub fn long_path(p: &Path) -> String {
    let s = p.to_string_lossy();
    if s.starts_with(r"\\?\") {
        s.into_owned()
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

pub fn join(dir: &str, name: &str) -> String {
    if dir.ends_with('\\') {
        format!("{dir}{name}")
    } else {
        format!("{dir}\\{name}")
    }
}

/// List one folder. `dir` should be a `\\?\` path.
pub fn list_dir(dir: &str) -> io::Result<Vec<Entry>> {
    let pattern = wide(join(dir, "*"));
    let mut data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
    let h = unsafe {
        FindFirstFileExW(
            pattern.as_ptr(),
            FindExInfoBasic,
            &mut data as *mut _ as *mut _,
            FindExSearchNameMatch,
            std::ptr::null(),
            FIND_FIRST_EX_LARGE_FETCH,
        )
    };
    if h == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let mut out = Vec::new();
    loop {
        let name = from_wide(&data.cFileName);
        if name != "." && name != ".." {
            let attrs = data.dwFileAttributes;
            let reparse = attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0;
            // dwReserved0 holds the reparse tag. Name surrogates are symlinks,
            // junctions and mount points; cloud placeholders are not.
            let link = reparse && data.dwReserved0 & 0x2000_0000 != 0;
            let ft = (data.ftLastWriteTime.dwHighDateTime as u64) << 32 | data.ftLastWriteTime.dwLowDateTime as u64;
            let is_dir = attrs & FILE_ATTRIBUTE_DIRECTORY != 0;
            let size = (data.nFileSizeHigh as u64) << 32 | data.nFileSizeLow as u64;
            let cloud = attrs & CLOUD_ATTRS != 0;
            let disk_size = if is_dir || cloud {
                0
            } else if attrs & (FILE_ATTRIBUTE_SPARSE_FILE | FILE_ATTRIBUTE_COMPRESSED) != 0 {
                compressed_size(&join(dir, &name)).unwrap_or(size)
            } else {
                size
            };
            out.push(Entry { name, is_dir, size, disk_size, modified: filetime_to_unix(ft), link, cloud });
        }
        if unsafe { FindNextFileW(h, &mut data) } == 0 {
            break;
        }
    }
    unsafe { FindClose(h) };
    Ok(out)
}

/// Thread pool sized for I/O: SSDs serve many outstanding requests at once.
pub fn io_pool() -> rayon::ThreadPool {
    let n = std::thread::available_parallelism().map_or(8, |n| n.get());
    rayon::ThreadPoolBuilder::new()
        .num_threads((n * 2).clamp(8, 64))
        .stack_size(16 << 20)
        .build()
        .expect("thread pool")
}

struct Ctx<'a> {
    p: &'a Progress,
    errors: AtomicU64,
    ext: Mutex<ExtMap>,
    dirs: AtomicU64,
}

fn scan_dir(dir: String, name: Box<str>, ctx: &Ctx) -> DirNode {
    let mut node = DirNode::new(name);
    if ctx.p.is_cancelled() {
        return node;
    }
    let entries = match list_dir(&dir) {
        Ok(e) => e,
        Err(_) => {
            ctx.errors.fetch_add(1, Relaxed);
            node.error = true;
            return node;
        }
    };
    if ctx.dirs.fetch_add(1, Relaxed) % 512 == 0 {
        ctx.p.set_message(short_path(&dir).display().to_string());
    }
    let mut files = Vec::new();
    let mut subdirs = Vec::new();
    let mut local_ext = ExtMap::new();
    let mut bytes = 0;
    for e in entries {
        if e.is_dir {
            if !e.link {
                subdirs.push(e.name);
            }
        } else {
            // Disk usage means bytes actually stored on this disk.
            bytes += e.disk_size;
            add_ext(&mut local_ext, &e.name, e.disk_size);
            files.push(FileItem { name: e.name.into(), size: e.disk_size, modified: e.modified });
        }
    }
    ctx.p.add_items(files.len() as u64);
    ctx.p.add_bytes(bytes);
    if !local_ext.is_empty() {
        let mut g = ctx.ext.lock().unwrap();
        for (k, (c, b)) in local_ext {
            let e = g.entry(k).or_default();
            e.0 += c;
            e.1 += b;
        }
    }
    node.add_files(files);
    let children: Vec<DirNode> = subdirs
        .into_par_iter()
        .map(|n| {
            let path = join(&dir, &n);
            scan_dir(path, n.into(), ctx)
        })
        .collect();
    node.add_dirs(children);
    node
}

/// Scan a folder or a whole drive (e.g. `C:\`).
pub fn scan(root: &Path, p: &Progress) -> ScanResult {
    let start = Instant::now();
    let ctx = Ctx { p, errors: AtomicU64::new(0), ext: Mutex::new(ExtMap::new()), dirs: AtomicU64::new(0) };
    let display = root.to_string_lossy().into_owned();
    let node = io_pool().install(|| scan_dir(long_path(root), display.into(), &ctx));
    scan::finish(
        root.to_path_buf(),
        node,
        ctx.ext.into_inner().unwrap(),
        ctx.errors.into_inner(),
        start.elapsed(),
        ScanMethod::Walker,
        p.is_cancelled(),
    )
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
        assert_eq!(res.root.size, 1500);
        assert_eq!(res.root.file_count, 2);
        assert_eq!(res.root.dirs[0].name.as_ref(), "a");
        assert_eq!(res.top_files[0].path, r.join("one.bin"));
        assert!(res.ext_stats.iter().any(|e| e.ext == "bin" && e.bytes == 1000));
    }

    #[test]
    fn long_paths() {
        assert_eq!(long_path(Path::new(r"C:\x")), r"\\?\C:\x");
        assert_eq!(short_path(r"\\?\C:\x"), PathBuf::from(r"C:\x"));
        assert_eq!(join(r"\\?\C:\", "a"), r"\\?\C:\a");
    }
}
