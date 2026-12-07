//! Duplicate finder: group by size, then a 64 KB prefix hash (xxh3), then a
//! full BLAKE3 hash. Hard links to the same file are not reported.

use crate::walker::{io_pool, join, list_dir, long_path, short_path};
use crate::{safety, Progress};
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, Read};
use std::os::windows::io::AsRawHandle;
use std::path::PathBuf;
use windows_sys::Win32::Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION};

pub const PHASE_LIST: u32 = 1;
pub const PHASE_PREFIX: u32 = 2;
pub const PHASE_FULL: u32 = 3;
const PREFIX: usize = 64 * 1024;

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

struct Candidate {
    path: String,
    size: u64,
    modified: u64,
}

fn collect(dir: String, min: u64, p: &Progress) -> Vec<Candidate> {
    if p.is_cancelled() || safety::is_system_dir(&short_path(&dir)) {
        return Vec::new();
    }
    let Ok(entries) = list_dir(&dir) else { return Vec::new() };
    let mut out = Vec::new();
    let mut subdirs = Vec::new();
    for e in entries {
        if e.is_dir {
            if !e.link {
                subdirs.push(join(&dir, &e.name));
            }
        } else if e.size >= min && !e.link && !e.cloud {
            // Cloud placeholders are skipped: hashing them would download them.
            p.add_items(1);
            out.push(Candidate { path: join(&dir, &e.name), size: e.size, modified: e.modified });
        }
    }
    let nested: Vec<Candidate> = subdirs.into_par_iter().flat_map_iter(|d| collect(d, min, p)).collect();
    out.extend(nested);
    out
}

/// (volume serial, file index) identifies a file across hard links.
fn file_id(f: &File) -> Option<(u32, u64)> {
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    let ok = unsafe { GetFileInformationByHandle(f.as_raw_handle() as _, &mut info) };
    (ok != 0).then(|| (info.dwVolumeSerialNumber, (info.nFileIndexHigh as u64) << 32 | info.nFileIndexLow as u64))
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

fn prefix_hash(path: &str) -> Option<((u32, u64), u128)> {
    let mut f = File::open(path).ok()?;
    let id = file_id(&f)?;
    let mut buf = vec![0u8; PREFIX];
    let n = read_up_to(&mut f, &mut buf).ok()?;
    Some((id, xxhash_rust::xxh3::xxh3_128(&buf[..n])))
}

fn full_hash(path: &str, p: &Progress) -> Option<[u8; 32]> {
    let mut f = File::open(path).ok()?;
    let mut h = blake3::Hasher::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        if p.is_cancelled() {
            return None;
        }
        let n = f.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        p.add_bytes(n as u64);
    }
    Some(*h.finalize().as_bytes())
}

fn to_group(size: u64, files: Vec<&Candidate>) -> DupGroup {
    let mut files: Vec<DupFile> =
        files.into_iter().map(|c| DupFile { path: short_path(&c.path), modified: c.modified }).collect();
    files.sort_by(|a, b| a.modified.cmp(&b.modified).then_with(|| a.path.cmp(&b.path)));
    DupGroup { size, files }
}

pub fn find(roots: &[PathBuf], min_size: u64, p: &Progress) -> Vec<DupGroup> {
    io_pool().install(|| find_inner(roots, min_size.max(1), p))
}

fn find_inner(roots: &[PathBuf], min_size: u64, p: &Progress) -> Vec<DupGroup> {
    // 1. list files
    p.set_phase(PHASE_LIST);
    let mut seen = HashSet::new();
    let mut all: Vec<Candidate> = Vec::new();
    for r in roots {
        for c in collect(long_path(r), min_size, p) {
            if seen.insert(c.path.to_lowercase()) {
                all.push(c);
            }
        }
    }
    if p.is_cancelled() {
        return Vec::new();
    }

    // 2. same size
    let mut by_size: HashMap<u64, Vec<usize>> = HashMap::new();
    for (i, c) in all.iter().enumerate() {
        by_size.entry(c.size).or_default().push(i);
    }
    let candidates: Vec<usize> = by_size.into_values().filter(|v| v.len() > 1).flatten().collect();

    // 3. prefix hash (also drops extra hard links)
    p.set_phase(PHASE_PREFIX);
    p.set_total(candidates.len() as u64);
    let hashed: Vec<(usize, (u32, u64), u128)> = candidates
        .par_iter()
        .filter_map(|&i| {
            if p.is_cancelled() {
                return None;
            }
            let r = prefix_hash(&all[i].path).map(|(id, h)| (i, id, h));
            p.inc_done(1);
            r
        })
        .collect();
    let mut by_prefix: HashMap<(u64, u128), Vec<usize>> = HashMap::new();
    let mut ids = HashSet::new();
    for (i, id, h) in hashed {
        if ids.insert(id) {
            by_prefix.entry((all[i].size, h)).or_default().push(i);
        }
    }
    let mut groups: Vec<DupGroup> = Vec::new();
    let mut need_full: Vec<usize> = Vec::new();
    for ((size, _), v) in by_prefix {
        if v.len() < 2 {
            continue;
        }
        if size as usize <= PREFIX {
            groups.push(to_group(size, v.iter().map(|&i| &all[i]).collect()));
        } else {
            need_full.extend(v);
        }
    }

    // 4. full hash for larger files
    p.set_phase(PHASE_FULL);
    p.set_total(need_full.len() as u64);
    let full: Vec<(usize, [u8; 32])> = need_full
        .par_iter()
        .filter_map(|&i| {
            let r = full_hash(&all[i].path, p).map(|h| (i, h));
            p.inc_done(1);
            r
        })
        .collect();
    if p.is_cancelled() {
        return Vec::new();
    }
    let mut by_full: HashMap<(u64, [u8; 32]), Vec<usize>> = HashMap::new();
    for (i, h) in full {
        by_full.entry((all[i].size, h)).or_default().push(i);
    }
    for ((size, _), v) in by_full {
        if v.len() > 1 {
            groups.push(to_group(size, v.iter().map(|&i| &all[i]).collect()));
        }
    }
    groups.sort_by(|a, b| b.wasted().cmp(&a.wasted()));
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
}
