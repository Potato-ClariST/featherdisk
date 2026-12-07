//! Duplicate finder: group by size, then a fast prefix hash (xxh3), then a
//! full BLAKE3 hash. Hard links to the same file are not reported.

use crate::scan::FxHashSet;
use crate::walker::{cpu_pool, io_pool, long_path_wide, short_path_wide, visit_dir_wide};
use crate::{safety, Progress};
use rayon::prelude::*;
use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use windows_sys::Win32::Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION};

pub const PHASE_LIST: u32 = 1;
pub const PHASE_PREFIX: u32 = 2;
pub const PHASE_FULL: u32 = 3;
const PREFIX: usize = 64 * 1024;
const FAST_PREFIX: usize = 4096;
const FILE_FLAG_SEQUENTIAL_SCAN: u32 = 0x0800_0000;

#[derive(Clone, Debug)]
pub struct DupFile {
    pub path: PathBuf,
    /// Unix seconds.
    pub modified: u64,
}

#[derive(Clone, Debug)]
pub struct DupGroup {
    pub size: u64,
    pub files: Vec<DupFile>,
}

impl DupGroup {
    /// Bytes freed by keeping only one copy.
    pub fn wasted(&self) -> u64 {
        self.size * (self.files.len() as u64).saturating_sub(1)
    }
}

#[derive(Clone, Copy)]
struct FileRec {
    size: u64,
    dir_idx: u32,
    name_off: u32,
    modified: u32,
    name_len: u16,
}

#[derive(Default)]
struct CollectSlot {
    dirs: Vec<Box<str>>,
    names: Vec<u8>,
    files: Vec<FileRec>,
}

struct FileArena {
    dirs: Vec<Box<str>>,
    names: Vec<u8>,
    files: Vec<FileRec>,
}

impl FileArena {
    fn name(&self, f: &FileRec) -> &str {
        let s = f.name_off as usize;
        std::str::from_utf8(&self.names[s..s + f.name_len as usize]).unwrap_or("")
    }

    fn path(&self, f: &FileRec) -> PathBuf {
        Path::new(&*self.dirs[f.dir_idx as usize]).join(self.name(f))
    }

    fn push_long_path(&self, f: &FileRec, out: &mut String) {
        out.clear();
        let dir = &*self.dirs[f.dir_idx as usize];
        let name = self.name(f);
        if dir.starts_with(r"\\?\") {
            out.push_str(dir);
        } else if let Some(unc) = dir.strip_prefix(r"\\") {
            out.push_str(r"\\?\UNC\");
            out.push_str(unc);
        } else {
            out.push_str(r"\\?\");
            out.push_str(dir);
        }
        if !out.ends_with('\\') {
            out.push('\\');
        }
        out.push_str(name);
    }
}

fn collect_dir(dir_wide: &mut Vec<u16>, min: u64, p: &Progress, slots: &[Mutex<CollectSlot>]) {
    if p.is_cancelled() {
        return;
    }
    let short = short_path_wide(dir_wide, None);
    if safety::is_system_dir(&short) {
        return;
    }
    let mut subdirs: Vec<Vec<u16>> = Vec::new();
    let slot_idx = io_pool().current_thread_index().unwrap_or(0) % slots.len();
    let mut added_items = 0u64;

    {
        let mut slot = slots[slot_idx].lock().unwrap();
        let mut dir_idx: Option<u32> = None;
        let ok = visit_dir_wide(dir_wide, |e, _| {
            if e.is_dir {
                if !e.link {
                    subdirs.push(e.name_wide.to_vec());
                }
            } else if e.size >= min && !e.link && !e.cloud {
                let d_idx = match dir_idx {
                    Some(i) => i,
                    None => {
                        let i = slot.dirs.len() as u32;
                        slot.dirs.push(short.to_string_lossy().into_owned().into_boxed_str());
                        dir_idx = Some(i);
                        i
                    }
                };
                let name = String::from_utf16_lossy(e.name_wide);
                let bytes = name.as_bytes();
                let len = bytes.len().min(u16::MAX as usize);
                let off = slot.names.len() as u32;
                slot.names.extend_from_slice(&bytes[..len]);
                slot.files.push(FileRec {
                    size: e.size,
                    dir_idx: d_idx,
                    name_off: off,
                    modified: e.modified.min(u32::MAX as u64) as u32,
                    name_len: len as u16,
                });
                added_items += 1;
            }
        });
        if ok.is_err() {
            return;
        }
    }

    if added_items > 0 {
        p.add_items(added_items);
    }

    if subdirs.len() == 1 {
        let sub = subdirs.pop().unwrap();
        let orig = dir_wide.len();
        if dir_wide.last() != Some(&(b'\\' as u16)) {
            dir_wide.push(b'\\' as u16);
        }
        dir_wide.extend_from_slice(&sub);
        collect_dir(dir_wide, min, p, slots);
        dir_wide.truncate(orig);
    } else if !subdirs.is_empty() {
        let base_wide = dir_wide.as_slice();
        subdirs.into_par_iter().for_each(|sub| {
            let mut child_wide = Vec::with_capacity(base_wide.len() + 1 + sub.len());
            child_wide.extend_from_slice(base_wide);
            if child_wide.last() != Some(&(b'\\' as u16)) {
                child_wide.push(b'\\' as u16);
            }
            child_wide.extend_from_slice(&sub);
            collect_dir(&mut child_wide, min, p, slots);
        });
    }
}

/// Drop overlapping roots so no directory is scanned twice.
fn prune_roots(roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut norm_roots: Vec<(String, PathBuf)> = roots
        .iter()
        .map(|r| (safety::norm(r), r.clone()))
        .collect();
    norm_roots.sort_by_key(|(n, _)| n.len());
    let mut kept: Vec<(String, PathBuf)> = Vec::with_capacity(norm_roots.len());
    for (n, orig) in norm_roots {
        let covered = kept.iter().any(|(k, _)| {
            n == *k || (n.starts_with(k.as_str()) && n.as_bytes().get(k.len()) == Some(&b'\\'))
        });
        if !covered {
            kept.push((n, orig));
        }
    }
    kept.into_iter().map(|(_, p)| p).collect()
}

/// ((volume serial, file index), actual_size) identifies a file across hard links.
fn file_info(f: &File) -> Option<((u32, u64), u64)> {
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    let ok = unsafe { GetFileInformationByHandle(f.as_raw_handle() as _, &mut info) };
    if ok == 0 {
        return None;
    }
    let id = (info.dwVolumeSerialNumber, (info.nFileIndexHigh as u64) << 32 | info.nFileIndexLow as u64);
    let size = (info.nFileSizeHigh as u64) << 32 | info.nFileSizeLow as u64;
    Some((id, size))
}

fn read_up_to(f: &mut File, buf: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match f.read(&mut buf[n..])? {
            0 => break,
            k => n += k,
        }
    }
    Ok(n)
}

fn prefix_hash(path: &str, expected_size: u64, buf: &mut [u8]) -> Option<((u32, u64), u128)> {
    let mut f = File::open(path).ok()?;
    let (id, actual_size) = file_info(&f)?;
    if actual_size != expected_size {
        return None;
    }
    let want = if expected_size <= PREFIX as u64 { PREFIX } else { FAST_PREFIX };
    let n = read_up_to(&mut f, &mut buf[..want]).ok()?;
    Some((id, xxhash_rust::xxh3::xxh3_128(&buf[..n])))
}

fn full_hash(path: &str, buf: &mut [u8], p: &Progress) -> Option<[u8; 32]> {
    let mut f = OpenOptions::new().read(true).custom_flags(FILE_FLAG_SEQUENTIAL_SCAN).open(path).ok()?;
    let mut h = blake3::Hasher::new();
    loop {
        if p.is_cancelled() {
            return None;
        }
        let n = f.read(buf).ok()?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        p.add_bytes(n as u64);
    }
    Some(*h.finalize().as_bytes())
}

fn to_group(arena: &FileArena, size: u64, indices: &[usize]) -> DupGroup {
    let mut files: Vec<DupFile> = indices
        .iter()
        .map(|&i| {
            let f = &arena.files[i];
            DupFile { path: arena.path(f), modified: f.modified as u64 }
        })
        .collect();
    files.sort_by(|a, b| a.modified.cmp(&b.modified).then_with(|| a.path.cmp(&b.path)));
    DupGroup { size, files }
}

pub fn find(roots: &[PathBuf], min_size: u64, p: &Progress) -> Vec<DupGroup> {
    find_inner(roots, min_size.max(1), p)
}

fn find_inner(roots: &[PathBuf], min_size: u64, p: &Progress) -> Vec<DupGroup> {
    // 1. list files
    p.set_phase(PHASE_LIST);
    let unique_roots = prune_roots(roots);
    let pool = io_pool();
    let n_slots = pool.current_num_threads() + 1;
    let slots: Vec<Mutex<CollectSlot>> = (0..n_slots).map(|_| Mutex::new(CollectSlot::default())).collect();

    pool.install(|| {
        unique_roots.par_iter().for_each(|r| {
            let mut w = long_path_wide(r);
            collect_dir(&mut w, min_size, p, &slots);
        });
    });
    if p.is_cancelled() {
        return Vec::new();
    }

    let mut arena = FileArena { dirs: Vec::new(), names: Vec::new(), files: Vec::new() };
    for s in slots {
        let s = s.into_inner().unwrap();
        let dir_base = arena.dirs.len() as u32;
        let name_base = arena.names.len() as u32;
        arena.dirs.extend(s.dirs);
        arena.names.extend_from_slice(&s.names);
        for mut f in s.files {
            f.dir_idx += dir_base;
            f.name_off += name_base;
            arena.files.push(f);
        }
    }

    // 2. same size (in-place compaction: drop unique sizes)
    arena.files.sort_unstable_by_key(|f| f.size);
    let mut write = 0usize;
    let mut i = 0usize;
    while i < arena.files.len() {
        let sz = arena.files[i].size;
        let mut j = i + 1;
        while j < arena.files.len() && arena.files[j].size == sz {
            j += 1;
        }
        if j - i >= 2 {
            if write != i {
                arena.files.copy_within(i..j, write);
            }
            write += j - i;
        }
        i = j;
    }
    arena.files.truncate(write);
    if arena.files.is_empty() {
        return Vec::new();
    }

    // 3. prefix hash (also drops extra hard links deterministically)
    p.set_phase(PHASE_PREFIX);
    p.set_total(arena.files.len() as u64);
    let mut hashed: Vec<(usize, (u32, u64), u128)> = cpu_pool().install(|| {
        (0..arena.files.len())
            .into_par_iter()
            .map_init(
                || (vec![0u8; PREFIX], String::with_capacity(260)),
                |(buf, path_buf), idx| {
                    if p.is_cancelled() {
                        return None;
                    }
                    let f = &arena.files[idx];
                    arena.push_long_path(f, path_buf);
                    let r = prefix_hash(path_buf, f.size, buf).map(|(id, h)| (idx, id, h));
                    p.inc_done(1);
                    r
                },
            )
            .flatten()
            .collect()
    });
    if p.is_cancelled() {
        return Vec::new();
    }

    // Deterministic hard-link deduplication by path order.
    hashed.par_sort_unstable_by(|a, b| {
        let fa = &arena.files[a.0];
        let fb = &arena.files[b.0];
        arena.dirs[fa.dir_idx as usize]
            .cmp(&arena.dirs[fb.dir_idx as usize])
            .then_with(|| arena.name(fa).cmp(arena.name(fb)))
    });
    let mut ids = FxHashSet::default();
    let mut by_prefix: Vec<(u64, u128, usize)> = Vec::with_capacity(hashed.len());
    for (idx, id, h) in hashed {
        if ids.insert(id) {
            by_prefix.push((arena.files[idx].size, h, idx));
        }
    }
    drop(ids);
    by_prefix.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    let mut groups: Vec<DupGroup> = Vec::new();
    let mut need_full: Vec<usize> = Vec::new();
    let mut run_indices: Vec<usize> = Vec::new();
    let mut k = 0usize;
    while k < by_prefix.len() {
        let (sz, ph, _) = by_prefix[k];
        let mut end = k + 1;
        while end < by_prefix.len() && by_prefix[end].0 == sz && by_prefix[end].1 == ph {
            end += 1;
        }
        if end - k >= 2 {
            if sz as usize <= PREFIX {
                run_indices.clear();
                run_indices.extend(by_prefix[k..end].iter().map(|x| x.2));
                groups.push(to_group(&arena, sz, &run_indices));
            } else {
                need_full.extend(by_prefix[k..end].iter().map(|x| x.2));
            }
        }
        k = end;
    }
    drop(by_prefix);

    // 4. full hash for larger files
    p.set_phase(PHASE_FULL);
    p.set_total(need_full.len() as u64);
    let mut full: Vec<(u64, [u8; 32], usize)> = cpu_pool().install(|| {
        need_full
            .par_iter()
            .map_init(
                || (vec![0u8; 256 * 1024], String::with_capacity(260)),
                |(buf, path_buf), &idx| {
                    if p.is_cancelled() {
                        return None;
                    }
                    let f = &arena.files[idx];
                    arena.push_long_path(f, path_buf);
                    let r = full_hash(path_buf, buf, p).map(|h| (f.size, h, idx));
                    p.inc_done(1);
                    r
                },
            )
            .flatten()
            .collect()
    });
    if p.is_cancelled() {
        return Vec::new();
    }

    full.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let mut m = 0usize;
    while m < full.len() {
        let (sz, fh, _) = full[m];
        let mut end = m + 1;
        while end < full.len() && full[end].0 == sz && full[end].1 == fh {
            end += 1;
        }
        if end - m >= 2 {
            run_indices.clear();
            run_indices.extend(full[m..end].iter().map(|x| x.2));
            groups.push(to_group(&arena, sz, &run_indices));
        }
        m = end;
    }
    groups.sort_by(|a, b| b.wasted().cmp(&a.wasted()));
    crate::walker::trim_heap();
    groups
}

/// Default selection: keep the oldest copy, select the rest.
pub fn auto_select(group: &DupGroup) -> Vec<bool> {
    (0..group.files.len()).map(|i| i != 0).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn finds_duplicates_and_ignores_hardlinks() {
        let d = tempfile::tempdir().unwrap();
        let big: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        let mut other = big.clone();
        *other.last_mut().unwrap() ^= 1; // same size & prefix, different tail
        fs::create_dir(d.path().join("sub")).unwrap();
        fs::write(d.path().join("a.bin"), &big).unwrap();
        fs::write(d.path().join("sub/b.bin"), &big).unwrap();
        fs::write(d.path().join("c.bin"), &other).unwrap();
        fs::write(d.path().join("s1.txt"), b"hello").unwrap();
        fs::write(d.path().join("s2.txt"), b"hello").unwrap();
        fs::hard_link(d.path().join("s1.txt"), d.path().join("s1-link.txt")).unwrap();
        let groups = find(&[d.path().to_path_buf()], 1, &Progress::new());
        assert_eq!(groups.len(), 2, "{groups:?}");
        let big_group = groups.iter().find(|g| g.size == 200_000).unwrap();
        assert_eq!(big_group.files.len(), 2);
        let small = groups.iter().find(|g| g.size == 5).unwrap();
        assert_eq!(small.files.len(), 2); // link counted once
    }

    #[test]
    fn finds_duplicates_and_prunes_overlapping_roots() {
        let d = tempfile::tempdir().unwrap();
        let big: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        let mut other = big.clone();
        *other.last_mut().unwrap() ^= 1;
        fs::create_dir(d.path().join("sub")).unwrap();
        fs::write(d.path().join("a.bin"), &big).unwrap();
        fs::write(d.path().join("sub/b.bin"), &big).unwrap();
        fs::write(d.path().join("c.bin"), &other).unwrap();
        fs::write(d.path().join("s1.txt"), b"hello").unwrap();
        fs::write(d.path().join("s2.txt"), b"hello").unwrap();
        // Passing both parent and child root must not double-count s1.txt/b.bin as duplicates of themselves.
        let groups = find(&[d.path().join("sub"), d.path().to_path_buf()], 1, &Progress::new());
        assert_eq!(groups.len(), 2, "{groups:?}");
        let big_group = groups.iter().find(|g| g.size == 200_000).unwrap();
        assert_eq!(big_group.files.len(), 2);
        let small = groups.iter().find(|g| g.size == 5).unwrap();
        assert_eq!(small.files.len(), 2);
    }
}
