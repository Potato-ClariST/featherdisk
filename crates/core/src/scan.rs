//! Result types shared by the directory walker and the MFT reader.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};
use std::ops::Range;
use std::path::PathBuf;
use std::time::Duration;

/// Files at least this big are always listed individually.
pub const BIG_FILE: u64 = 256 * 1024;
/// The largest few files of every folder are listed even when small.
pub const KEEP_LARGEST: usize = 8;
pub const TOP_FILES: usize = 1000;

/// Fast non-cryptographic hasher for internal lookup tables (zero dependencies).
#[derive(Default)]
pub struct FxHasher(u64);

const FX_K: u64 = 0x517cc1b727220a95;

impl FxHasher {
    #[inline]
    fn add(&mut self, v: u64) {
        self.0 = (self.0.rotate_left(5) ^ v).wrapping_mul(FX_K);
    }
}

impl Hasher for FxHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
    #[inline]
    fn write(&mut self, mut bytes: &[u8]) {
        while bytes.len() >= 8 {
            let v = u64::from_le_bytes(bytes[..8].try_into().unwrap());
            self.add(v);
            bytes = &bytes[8..];
        }
        if bytes.len() >= 4 {
            let v = u32::from_le_bytes(bytes[..4].try_into().unwrap()) as u64;
            self.add(v);
            bytes = &bytes[4..];
        }
        if bytes.len() >= 2 {
            let v = u16::from_le_bytes(bytes[..2].try_into().unwrap()) as u64;
            self.add(v);
            bytes = &bytes[2..];
        }
        if !bytes.is_empty() {
            self.add(bytes[0] as u64);
        }
    }
    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.add(i as u64);
    }
    #[inline]
    fn write_u16(&mut self, i: u16) {
        self.add(i as u64);
    }
    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.add(i as u64);
    }
    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.add(i);
    }
    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.add(i as u64);
    }
}

pub type FxBuildHasher = BuildHasherDefault<FxHasher>;
pub type FxHashMap<K, V> = HashMap<K, V, FxBuildHasher>;
pub type FxHashSet<K> = HashSet<K, FxBuildHasher>;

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

/// On-demand file listing for an expanded folder in the UI.
#[derive(Clone, Debug, Default)]
pub struct DirFiles {
    pub files: Vec<FileItem>,
    pub other_files: u64,
    pub other_size: u64,
}

impl DirFiles {
    /// Keep the largest files + any >= BIG_FILE; aggregate the rest.
    pub fn from_files(mut files: Vec<FileItem>) -> Self {
        files.sort_unstable_by_key(|f| Reverse(f.size));
        let mut kept = Vec::new();
        let mut other_files = 0u64;
        let mut other_size = 0u64;
        for (i, f) in files.into_iter().enumerate() {
            if i < KEEP_LARGEST || f.size >= BIG_FILE {
                kept.push(f);
            } else {
                other_files += 1;
                other_size += f.size;
            }
        }
        DirFiles { files: kept, other_files, other_size }
    }
}

/// Compact 32-byte directory entry in `ScanTree`.
#[derive(Clone, Copy, Debug, Default)]
pub struct DirEntry {
    /// Total bytes below this folder (inclusive of own files).
    pub size: u64,
    pub name_off: u32,
    pub first_child: u32,
    pub child_count: u32,
    /// Total files below this folder (inclusive of own files).
    pub file_count: u32,
    pub own_files: u32,
    pub name_len: u16,
    /// Bit 0: folder could not be read.
    pub flags: u16,
}

const _: () = assert!(std::mem::size_of::<DirEntry>() == 32);

pub const DIR_FLAG_ERROR: u16 = 1;

/// Flat arena storing the scanned directory hierarchy without per-node heap allocations.
#[derive(Clone, Debug, Default)]
pub struct ScanTree {
    /// Index 0 is the root directory. Siblings are contiguous at
    /// `first_child..first_child + child_count`, sorted largest-first by `size`.
    pub dirs: Vec<DirEntry>,
    /// Contiguous UTF-8 directory names referenced by `name_off..name_off + name_len`.
    pub names: Vec<u8>,
}

impl ScanTree {
    pub fn root(&self) -> &DirEntry {
        &self.dirs[0]
    }

    pub fn dir(&self, id: u32) -> &DirEntry {
        &self.dirs[id as usize]
    }

    pub fn name(&self, id: u32) -> &str {
        let d = &self.dirs[id as usize];
        let start = d.name_off as usize;
        let end = start + d.name_len as usize;
        std::str::from_utf8(&self.names[start..end]).unwrap_or("")
    }

    pub fn children(&self, id: u32) -> Range<u32> {
        let d = &self.dirs[id as usize];
        d.first_child..d.first_child + d.child_count
    }

    pub fn own_size(&self, id: u32) -> u64 {
        let d = &self.dirs[id as usize];
        let child_bytes: u64 = self.children(id).map(|c| self.dirs[c as usize].size).sum();
        d.size.saturating_sub(child_bytes)
    }

    pub fn error(&self, id: u32) -> bool {
        self.dirs[id as usize].flags & DIR_FLAG_ERROR != 0
    }

    /// Number of subdirectories below the root.
    pub fn dir_count(&self) -> u64 {
        self.dirs.len().saturating_sub(1) as u64
    }

    pub fn mem_bytes(&self) -> usize {
        self.dirs.capacity() * std::mem::size_of::<DirEntry>() + self.names.capacity()
    }

    pub fn shrink_to_fit(&mut self) {
        self.dirs.shrink_to_fit();
        self.names.shrink_to_fit();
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
    pub tree: ScanTree,
    pub total_dirs: u64,
    pub errors: u64,
    pub top_files: Vec<TopFile>,
    pub ext_stats: Vec<ExtStat>,
    pub elapsed: Duration,
    pub method: ScanMethod,
    pub cancelled: bool,
}

impl ScanResult {
    pub fn total_size(&self) -> u64 {
        self.tree.dirs.first().map_or(0, |d| d.size)
    }

    pub fn total_files(&self) -> u64 {
        self.tree.dirs.first().map_or(0, |d| d.file_count as u64)
    }
}

/// Lowercase extension without the dot ("" when none).
pub fn ext_of(name: &str) -> &str {
    match name.rfind('.') {
        Some(i) if i > 0 && i + 1 < name.len() && name.len() - i <= 12 => &name[i + 1..],
        _ => "",
    }
}

/// Inline stack-allocated lowercase extension key (zero heap allocation).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ExtKey {
    len: u8,
    buf: [u8; 23],
}

impl ExtKey {
    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.buf[..self.len as usize]).unwrap_or("")
    }

    fn push_char_lower(&mut self, c: char) {
        for lc in c.to_lowercase() {
            let mut tmp = [0u8; 4];
            let s = lc.encode_utf8(&mut tmp);
            let n = s.len();
            if self.len as usize + n <= self.buf.len() {
                self.buf[self.len as usize..self.len as usize + n].copy_from_slice(s.as_bytes());
                self.len += n as u8;
            }
        }
    }

    pub fn from_name(name: &str) -> Self {
        let ext = ext_of(name);
        if ext.is_empty() {
            return Self::default();
        }
        let mut k = Self::default();
        if ext.is_ascii() {
            let n = ext.len().min(k.buf.len());
            for (dst, &b) in k.buf[..n].iter_mut().zip(ext.as_bytes()) {
                *dst = b.to_ascii_lowercase();
            }
            k.len = n as u8;
        } else {
            for c in ext.chars() {
                k.push_char_lower(c);
            }
        }
        k
    }

    pub fn from_utf16(units: &[u16]) -> Self {
        let len = units.len();
        if len < 3 {
            return Self::default();
        }
        let low = len.saturating_sub(12).max(1);
        let mut dot = None;
        let mut i = len - 1;
        while i >= low {
            if units[i] == b'.' as u16 {
                if i + 1 < len {
                    dot = Some(i);
                }
                break;
            }
            i -= 1;
        }
        let Some(d) = dot else { return Self::default() };
        let tail = &units[d + 1..];
        let mut k = Self::default();
        if tail.iter().all(|&u| u < 0x80) {
            let n = tail.len().min(k.buf.len());
            for (dst, &u) in k.buf[..n].iter_mut().zip(tail) {
                *dst = (u as u8).to_ascii_lowercase();
            }
            k.len = n as u8;
        } else {
            for r in char::decode_utf16(tail.iter().copied()) {
                k.push_char_lower(r.unwrap_or(char::REPLACEMENT_CHARACTER));
            }
        }
        k
    }

    pub fn from_utf16_le(bytes: &[u8]) -> Self {
        let len = bytes.len() / 2;
        if len < 3 {
            return Self::default();
        }
        let low = len.saturating_sub(12).max(1);
        let mut dot = None;
        let mut i = len - 1;
        while i >= low {
            let u = u16::from_le_bytes([bytes[i * 2], bytes[i * 2 + 1]]);
            if u == b'.' as u16 {
                if i + 1 < len {
                    dot = Some(i);
                }
                break;
            }
            i -= 1;
        }
        let Some(d) = dot else { return Self::default() };
        let start = d + 1;
        let mut k = Self::default();
        let mut ascii = true;
        for j in start..len {
            let u = u16::from_le_bytes([bytes[j * 2], bytes[j * 2 + 1]]);
            if u >= 0x80 {
                ascii = false;
                break;
            }
        }
        if ascii {
            let n = (len - start).min(k.buf.len());
            for j in 0..n {
                k.buf[j] = bytes[(start + j) * 2].to_ascii_lowercase();
            }
            k.len = n as u8;
        } else {
            let iter = (start..len).map(|j| u16::from_le_bytes([bytes[j * 2], bytes[j * 2 + 1]]));
            for r in char::decode_utf16(iter) {
                k.push_char_lower(r.unwrap_or(char::REPLACEMENT_CHARACTER));
            }
        }
        k
    }
}

pub type ExtMap = FxHashMap<ExtKey, (u64, u64)>;

#[inline]
pub fn add_ext_key(map: &mut ExtMap, key: ExtKey, size: u64) {
    let e = map.entry(key).or_default();
    e.0 += 1;
    e.1 += size;
}

pub fn add_ext(map: &mut ExtMap, name: &str, size: u64) {
    add_ext_key(map, ExtKey::from_name(name), size);
}

pub fn merge_ext(dst: &mut ExtMap, src: ExtMap) {
    for (k, (c, b)) in src {
        let e = dst.entry(k).or_default();
        e.0 += c;
        e.1 += b;
    }
}

#[allow(clippy::too_many_arguments)]
pub fn finish(
    root_path: PathBuf,
    tree: ScanTree,
    ext: ExtMap,
    mut top_files: Vec<TopFile>,
    errors: u64,
    elapsed: Duration,
    method: ScanMethod,
    cancelled: bool,
) -> ScanResult {
    top_files.sort_unstable_by_key(|f| Reverse(f.size));
    top_files.truncate(TOP_FILES);
    let mut ext_stats: Vec<ExtStat> =
        ext.into_iter().map(|(ext, (count, bytes))| ExtStat { ext: ext.as_str().to_owned(), count, bytes }).collect();
    ext_stats.sort_unstable_by_key(|e| Reverse(e.bytes));
    let total_dirs = tree.dir_count();
    ScanResult { root_path, tree, total_dirs, errors, top_files, ext_stats, elapsed, method, cancelled }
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
        assert_eq!(ExtKey::from_name("a.TXT").as_str(), "txt");
        let u16s: Vec<u16> = "photo.JPG".encode_utf16().collect();
        assert_eq!(ExtKey::from_utf16(&u16s).as_str(), "jpg");
        let le: Vec<u8> = u16s.iter().flat_map(|u| u.to_le_bytes()).collect();
        assert_eq!(ExtKey::from_utf16_le(&le).as_str(), "jpg");
    }

    #[test]
    fn add_ext_merges_mixed_case() {
        let mut map = ExtMap::default();
        add_ext(&mut map, "a.jpg", 100);
        add_ext(&mut map, "B.JPG", 250);
        add_ext(&mut map, "c.Jpg", 50);
        let key = ExtKey::from_name("x.jpg");
        assert_eq!(map.get(&key), Some(&(3, 400)));
    }

    #[test]
    fn small_files_are_aggregated() {
        let files = (0..20).map(|i| FileItem { name: format!("{i}").into(), size: i, modified: 0 }).collect();
        let df = DirFiles::from_files(files);
        assert_eq!(df.files.len(), KEEP_LARGEST);
        assert_eq!(df.other_files, 20 - KEEP_LARGEST as u64);
        assert_eq!(df.files[0].size, 19);
    }
}
