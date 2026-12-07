//! Whole-drive scan by reading the NTFS Master File Table directly from the
//! volume (like WizTree). Needs administrator rights. Any surprise in the
//! on-disk structures returns an error and the caller falls back to the walker.

use crate::scan::{
    self, add_ext_key, merge_ext, DirEntry, ExtKey, ExtMap, FxHashMap, ScanMethod, ScanResult, ScanTree, TopFile,
    TOP_FILES,
};
use crate::walker::{cpu_pool, CLOUD_ATTRS};
use crate::win::filetime_to_unix;
use crate::Progress;
use rayon::prelude::*;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, VecDeque};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::sync_channel;
use std::time::Instant;

const ROOT_RECORD: u32 = 5;
const NO_BASE: u32 = u32::MAX;
const CHUNK: u64 = 2 << 20;
const FILE_FLAG_SEQUENTIAL_SCAN: u32 = 0x0800_0000;
const TOP_CANDIDATES: usize = TOP_FILES + 200;

fn bad(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}

#[inline]
fn u16_at(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
#[inline]
fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
#[inline]
fn u64_at(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

fn read_exact_at(f: &File, buf: &mut [u8], mut off: u64) -> io::Result<()> {
    let mut done = 0;
    while done < buf.len() {
        let n = f.seek_read(&mut buf[done..], off)?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        done += n;
        off += n as u64;
    }
    Ok(())
}

/// Undo the multi-sector "update sequence" protection of a record.
fn apply_fixup(rec: &mut [u8], sector: usize) -> bool {
    if sector < 2 || rec.len() < 8 {
        return false;
    }
    let off = u16_at(rec, 4) as usize;
    let count = u16_at(rec, 6) as usize;
    let Some(end) = count.checked_mul(2).and_then(|c| off.checked_add(c)) else {
        return false;
    };
    if count < 2 || end > rec.len() {
        return false;
    }
    let usn = [rec[off], rec[off + 1]];
    for i in 1..count {
        let Some(pos) = i.checked_mul(sector).and_then(|v| v.checked_sub(2)) else {
            return false;
        };
        if pos + 2 > rec.len() || rec[pos..pos + 2] != usn {
            return false;
        }
        rec[pos] = rec[off + 2 * i];
        rec[pos + 1] = rec[off + 2 * i + 1];
    }
    true
}

/// Decode a non-resident attribute's run list into (lcn, clusters) pairs.
fn parse_runs(data: &[u8]) -> io::Result<Vec<(u64, u64)>> {
    let mut runs = Vec::new();
    let mut i = 0;
    let mut lcn: i64 = 0;
    while i < data.len() && data[i] != 0 {
        let len_size = (data[i] & 0x0F) as usize;
        let off_size = (data[i] >> 4) as usize;
        i += 1;
        if len_size == 0 || len_size > 8 || off_size > 8 || i + len_size + off_size > data.len() {
            return Err(bad("bad run list"));
        }
        let mut len = 0u64;
        for k in 0..len_size {
            len |= (data[i + k] as u64) << (8 * k);
        }
        i += len_size;
        if off_size == 0 {
            return Err(bad("sparse MFT"));
        }
        let mut off: i64 = 0;
        for k in 0..off_size {
            off |= (data[i + k] as i64) << (8 * k);
        }
        let shift = 64 - 8 * off_size as u32;
        off = (off << shift) >> shift;
        i += off_size;
        lcn = lcn.checked_add(off).ok_or_else(|| bad("bad lcn"))?;
        if lcn < 0 {
            return Err(bad("bad lcn"));
        }
        runs.push((lcn as u64, len));
    }
    Ok(runs)
}

fn decode_utf16_le(bytes: &[u8]) -> String {
    let iter = bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]]));
    char::decode_utf16(iter).map(|r| r.unwrap_or(char::REPLACEMENT_CHARACTER)).collect()
}

struct RawParsed {
    is_dir: bool,
    base: u32,
    has_attr_list: bool,
    is_cloud: bool,
    /// Byte slice (start..end) inside `rec` for the best $FILE_NAME, plus (parent, namespace).
    name_range: Option<(usize, usize, u32, u8)>,
    size: Option<u64>,
    mtime: Option<u64>,
}

/// Walk an in-use FILE record's attributes without allocating.
fn parse_record_raw(rec: &mut [u8], sector: usize) -> Option<RawParsed> {
    if rec.len() < 0x30 || &rec[0..4] != b"FILE" {
        return None;
    }
    let flags = u16_at(rec, 0x16);
    if flags & 1 == 0 {
        return None;
    }
    if !apply_fixup(rec, sector) {
        return None;
    }
    let base_raw = u64_at(rec, 0x20) & 0xFFFF_FFFF_FFFF;
    let base = if base_raw == 0 { NO_BASE } else { base_raw.min(NO_BASE as u64 - 1) as u32 };
    let mut p = RawParsed {
        is_dir: flags & 2 != 0,
        base,
        has_attr_list: false,
        is_cloud: false,
        name_range: None,
        size: None,
        mtime: None,
    };
    let mut off = u16_at(rec, 0x14) as usize;
    while off + 16 <= rec.len() {
        let ty = u32_at(rec, off);
        if ty == 0xFFFF_FFFF {
            break;
        }
        let len = u32_at(rec, off + 4) as usize;
        if len < 16 || off + len > rec.len() {
            break;
        }
        let a = &rec[off..off + len];
        let non_resident = a[8] != 0;
        let name_len = a[9];
        match ty {
            // $STANDARD_INFORMATION: modification time + file attributes
            0x10 if !non_resident && len >= 0x18 => {
                let v = u16_at(a, 0x14) as usize;
                if v + 16 <= len {
                    p.mtime = Some(filetime_to_unix(u64_at(a, v + 8)));
                }
                if v + 0x24 <= len && (u32_at(a, v + 0x20) & CLOUD_ATTRS != 0) {
                    p.is_cloud = true;
                }
            }
            // $ATTRIBUTE_LIST: record spans extension MFT records
            0x20 => {
                p.has_attr_list = true;
            }
            // $FILE_NAME
            0x30 if !non_resident && len >= 0x18 => {
                let v = u16_at(a, 0x14) as usize;
                if v + 0x42 <= len {
                    let parent = (u64_at(a, v) & 0xFFFF_FFFF_FFFF).min(u32::MAX as u64) as u32;
                    let n = a[v + 0x40] as usize;
                    let ns = a[v + 0x41];
                    let end = v + 0x42 + n * 2;
                    if end <= len {
                        // Prefer the long (Win32 / POSIX) name over the 8.3 DOS name.
                        let replace = match p.name_range {
                            None => true,
                            Some((_, _, _, old_ns)) => old_ns == 2 && ns != 2,
                        };
                        if replace {
                            p.name_range = Some((off + v + 0x42, off + end, parent, ns));
                        }
                    }
                }
            }
            // unnamed $DATA: file size
            0x80 if name_len == 0 => {
                if !non_resident {
                    if len >= 0x18 {
                        p.size = Some(u32_at(a, 0x10) as u64);
                    }
                } else if len >= 0x38 && u64_at(a, 0x10) == 0 {
                    // Compressed / sparse (incl. cloud placeholders): count the
                    // clusters really allocated when CompressionUnit > 0.
                    let aflags = u16_at(a, 0x0C);
                    let runs_off = u16_at(a, 0x20);
                    let comp_unit = u16_at(a, 0x22);
                    p.size = Some(
                        if (aflags & 0x8001 != 0) && comp_unit > 0 && runs_off >= 0x48 && len >= 0x48 {
                            u64_at(a, 0x40)
                        } else {
                            u64_at(a, 0x30)
                        },
                    );
                }
            }
            _ => {}
        }
        off += len;
    }
    Some(p)
}

struct ParsedDir {
    id: u32,
    parent: u32,
    ns: u8,
    name: String,
}

struct ComplexPart {
    target: u32,
    is_base: bool,
    is_dir: bool,
    is_cloud: bool,
    name: Option<(String, u32, u8)>,
    size: Option<u64>,
    mtime: Option<u64>,
}

#[derive(Default)]
struct StripeAcc {
    exts: ExtMap,
    parent_totals: FxHashMap<u32, (u64, u32)>,
    dirs: Vec<ParsedDir>,
    complex: Vec<ComplexPart>,
    top: Vec<(u64, u64, u32, Box<str>)>,
}

#[derive(Default)]
struct ComplexRec {
    in_use: bool,
    is_dir: bool,
    is_cloud: bool,
    name: Option<String>,
    parent: u32,
    ns: u8,
    size: u64,
    mtime: u64,
}

#[derive(Clone, Copy)]
struct RawDir {
    parent: u32,
    name_off: u32,
    name_len: u16,
    ns: u8,
    own_files: u32,
    own_size: u64,
}

fn push_dir(
    mft_id: u32,
    parent: u32,
    ns: u8,
    name: &str,
    dir_map: &mut FxHashMap<u32, u32>,
    raw_dirs: &mut Vec<RawDir>,
    dir_names: &mut Vec<u8>,
) {
    if let Some(&idx) = dir_map.get(&mft_id) {
        let d = &mut raw_dirs[idx as usize];
        if d.ns == 2 && ns != 2 {
            let off = dir_names.len() as u32;
            let bytes = name.as_bytes();
            let len = bytes.len().min(u16::MAX as usize);
            dir_names.extend_from_slice(&bytes[..len]);
            d.name_off = off;
            d.name_len = len as u16;
            d.parent = parent;
            d.ns = ns;
        }
        return;
    }
    let off = dir_names.len() as u32;
    let bytes = name.as_bytes();
    let len = bytes.len().min(u16::MAX as usize);
    dir_names.extend_from_slice(&bytes[..len]);
    let idx = raw_dirs.len() as u32;
    raw_dirs.push(RawDir { parent, name_off: off, name_len: len as u16, ns, own_files: 0, own_size: 0 });
    dir_map.insert(mft_id, idx);
}

#[allow(clippy::too_many_arguments)]
fn build_scan_tree(
    root_name: String,
    dir_map: &FxHashMap<u32, u32>,
    raw_dirs: &[RawDir],
    dir_names: &[u8],
    top_candidates: Vec<(u64, u64, u32, Box<str>)>,
) -> io::Result<(ScanTree, Vec<TopFile>)> {
    let Some(&root_idx) = dir_map.get(&ROOT_RECORD) else {
        return Err(bad("no root directory"));
    };
    let d_len = raw_dirs.len();
    let mut parent_idx = vec![u32::MAX; d_len];
    let mut offsets = vec![0u32; d_len + 1];
    for (i, d) in raw_dirs.iter().enumerate() {
        if i as u32 == root_idx {
            continue;
        }
        if let Some(&p_idx) = dir_map.get(&d.parent) {
            if p_idx as usize != i {
                parent_idx[i] = p_idx;
                offsets[p_idx as usize + 1] += 1;
            }
        }
    }
    for i in 0..d_len {
        offsets[i + 1] += offsets[i];
    }
    let mut fill = offsets.clone();
    let mut kids = vec![0u32; offsets[d_len] as usize];
    for (i, &p_idx) in parent_idx.iter().enumerate() {
        if p_idx != u32::MAX {
            let slot = &mut fill[p_idx as usize];
            kids[*slot as usize] = i as u32;
            *slot += 1;
        }
    }

    let mut total_size = vec![0u64; d_len];
    let mut total_files = vec![0u32; d_len];
    let mut visited = vec![0u64; d_len.div_ceil(64)];
    let is_vis = |v: &[u64], idx: usize| (v[idx >> 6] & (1u64 << (idx & 63))) != 0;

    let mut stack: Vec<(u32, bool)> = Vec::with_capacity(1024);
    visited[root_idx as usize >> 6] |= 1u64 << (root_idx as usize & 63);
    stack.push((root_idx, false));
    while let Some((idx, post)) = stack.pop() {
        let i = idx as usize;
        let start = offsets[i] as usize;
        let end = offsets[i + 1] as usize;
        if !post {
            stack.push((idx, true));
            for k in start..end {
                let c = kids[k] as usize;
                if !is_vis(&visited, c) {
                    visited[c >> 6] |= 1u64 << (c & 63);
                    stack.push((c as u32, false));
                }
            }
        } else {
            let mut sz = raw_dirs[i].own_size;
            let mut fc = raw_dirs[i].own_files;
            for k in start..end {
                let c = kids[k] as usize;
                if parent_idx[c] == idx {
                    sz = sz.saturating_add(total_size[c]);
                    fc = fc.saturating_add(total_files[c]);
                }
            }
            total_size[i] = sz;
            total_files[i] = fc;
            kids[start..end].sort_unstable_by_key(|&c| Reverse(total_size[c as usize]));
        }
    }

    let mut tree = ScanTree {
        dirs: Vec::with_capacity(d_len),
        names: Vec::with_capacity(dir_names.len() + root_name.len()),
    };
    let root_bytes = root_name.as_bytes();
    let root_len = root_bytes.len().min(u16::MAX as usize);
    tree.names.extend_from_slice(&root_bytes[..root_len]);
    tree.dirs.push(DirEntry {
        size: total_size[root_idx as usize],
        name_off: 0,
        first_child: 0,
        child_count: 0,
        file_count: total_files[root_idx as usize],
        own_files: raw_dirs[root_idx as usize].own_files,
        name_len: root_len as u16,
        flags: 0,
    });

    let mut queue: VecDeque<u32> = VecDeque::new();
    queue.push_back(root_idx);
    let mut head = 0usize;
    while let Some(idx) = queue.pop_front() {
        let i = idx as usize;
        let start = offsets[i] as usize;
        let end = offsets[i + 1] as usize;
        let first_child = tree.dirs.len() as u32;
        let mut count = 0u32;
        for &c in &kids[start..end] {
            let ci = c as usize;
            if parent_idx[ci] != idx {
                continue;
            }
            let d = &raw_dirs[ci];
            let noff = tree.names.len() as u32;
            let s = d.name_off as usize;
            tree.names.extend_from_slice(&dir_names[s..s + d.name_len as usize]);
            tree.dirs.push(DirEntry {
                size: total_size[ci],
                name_off: noff,
                first_child: 0,
                child_count: 0,
                file_count: total_files[ci],
                own_files: d.own_files,
                name_len: d.name_len,
                flags: 0,
            });
            queue.push_back(c);
            count += 1;
        }
        tree.dirs[head].first_child = first_child;
        tree.dirs[head].child_count = count;
        head += 1;
    }

    // Reconstruct paths only for the top file candidates (<= ~1,200).
    let mut top_files = Vec::with_capacity(top_candidates.len());
    let mut segs: Vec<&str> = Vec::with_capacity(32);
    for (size, modified, parent_mft, fname) in top_candidates {
        let Some(&start_dir) = dir_map.get(&parent_mft) else { continue };
        if !is_vis(&visited, start_dir as usize) {
            continue;
        }
        segs.clear();
        let mut cur = start_dir;
        let mut ok = true;
        let mut depth = 0;
        while cur != root_idx {
            if depth >= 4096 {
                ok = false;
                break;
            }
            let d = &raw_dirs[cur as usize];
            let s = d.name_off as usize;
            let name = std::str::from_utf8(&dir_names[s..s + d.name_len as usize]).unwrap_or("");
            segs.push(name);
            let next = parent_idx[cur as usize];
            if next == u32::MAX {
                ok = false;
                break;
            }
            cur = next;
            depth += 1;
        }
        if !ok {
            continue;
        }
        let mut path = PathBuf::from(&root_name);
        for seg in segs.iter().rev() {
            path.push(seg);
        }
        path.push(&*fname);
        top_files.push(TopFile { path, size, modified });
    }

    Ok((tree, top_files))
}

pub fn scan_volume(letter: char, p: &Progress) -> io::Result<ScanResult> {
    let start = Instant::now();
    let vol = OpenOptions::new()
        .read(true)
        .share_mode(7) // read | write | delete
        .custom_flags(FILE_FLAG_SEQUENTIAL_SCAN)
        .open(format!(r"\\.\{letter}:"))?;
    let mut boot = [0u8; 512];
    read_exact_at(&vol, &mut boot, 0)?;
    if &boot[3..11] != b"NTFS    " {
        return Err(bad("not NTFS"));
    }
    let sector = u16_at(&boot, 0x0B) as usize;
    let spc = boot[0x0D] as u64;
    let cluster = sector as u64 * spc;
    let mft_lcn = u64_at(&boot, 0x30);
    let cpr = boot[0x40] as i8;
    if sector < 256 || !sector.is_power_of_two() || spc == 0 || cpr == 0 || cpr < -16 {
        return Err(bad("unexpected geometry"));
    }
    let rec_size = if cpr > 0 {
        (cpr as u64).checked_mul(cluster).ok_or_else(|| bad("unexpected geometry"))?
    } else {
        1u64 << ((-cpr) as u32)
    };
    if !(256..=65536).contains(&rec_size) || (rec_size as usize) % sector != 0 {
        return Err(bad("unexpected geometry"));
    }

    // Record 0 is $MFT itself; its $DATA run list tells us where the table lives.
    let rec0_off = mft_lcn.checked_mul(cluster).ok_or_else(|| bad("unexpected geometry"))?;
    let mut rec0 = vec![0u8; rec_size as usize];
    read_exact_at(&vol, &mut rec0, rec0_off)?;
    if &rec0[0..4] != b"FILE" || !apply_fixup(&mut rec0, sector) {
        return Err(bad("bad $MFT record"));
    }
    let (runs, mft_size_raw) = {
        let mut off = u16_at(&rec0, 0x14) as usize;
        let mut found = None;
        while off + 16 <= rec0.len() {
            let ty = u32_at(&rec0, off);
            let len = u32_at(&rec0, off + 4) as usize;
            if ty == 0xFFFF_FFFF || len < 16 || off + len > rec0.len() {
                break;
            }
            if ty == 0x80 && rec0[off + 9] == 0 && rec0[off + 8] != 0 && len >= 0x38 {
                let a = &rec0[off..off + len];
                let runs_off = u16_at(a, 0x20) as usize;
                if runs_off <= len {
                    found = Some((parse_runs(&a[runs_off..])?, u64_at(a, 0x30)));
                }
                break;
            }
            off += len;
        }
        found.ok_or_else(|| bad("no $MFT data"))?
    };

    let mut covered = 0u64;
    for &(_, clusters) in &runs {
        let run_bytes = clusters.checked_mul(cluster).ok_or_else(|| bad("bad run list"))?;
        if run_bytes % rec_size != 0 {
            return Err(bad("unaligned $MFT runs"));
        }
        covered = covered.saturating_add(run_bytes);
    }
    if covered < mft_size_raw {
        // $MFT's own run list continues in an extension record: rare, not handled.
        return Err(bad("fragmented $MFT"));
    }
    let mft_size = (mft_size_raw / rec_size) * rec_size;
    let n = (mft_size / rec_size) as usize;
    p.set_total(n as u64);
    p.set_message(format!("{letter}:\\ $MFT"));

    let chunk_bytes = ((CHUNK / rec_size) * rec_size).max(rec_size) as usize;
    let stripe_bytes = ((512 * rec_size) as usize).min(chunk_bytes);

    let mut dir_map: FxHashMap<u32, u32> = FxHashMap::default();
    let mut raw_dirs: Vec<RawDir> = Vec::new();
    let mut dir_names: Vec<u8> = Vec::new();
    let mut parent_totals: FxHashMap<u32, (u64, u32)> = FxHashMap::default();
    let mut complex_map: FxHashMap<u32, ComplexRec> = FxHashMap::default();
    let mut ext: ExtMap = ExtMap::default();
    let mut top_heap: BinaryHeap<Reverse<(u64, u64, u32, Box<str>)>> = BinaryHeap::new();
    let top_threshold = AtomicU64::new(0);
    let top_full = AtomicBool::new(false);

    // Reader thread streams into 2 recycled buffers while CPU pool parses in parallel.
    let (free_tx, free_rx) = sync_channel::<Vec<u8>>(2);
    let (work_tx, work_rx) = sync_channel::<io::Result<(usize, Vec<u8>, usize)>>(2);
    let _ = free_tx.send(vec![0u8; chunk_bytes]);
    let _ = free_tx.send(vec![0u8; chunk_bytes]);

    let pool = cpu_pool();
    std::thread::scope(|s| -> io::Result<()> {
        let vol = &vol;
        let runs = &runs;
        s.spawn(move || {
            let mut index = 0usize;
            let mut remaining = mft_size;
            for &(lcn, clusters) in runs {
                let Some(mut pos) = lcn.checked_mul(cluster) else {
                    let _ = work_tx.send(Err(bad("bad lcn")));
                    return;
                };
                let mut left = (clusters * cluster).min(remaining);
                while left > 0 {
                    if p.is_cancelled() {
                        return;
                    }
                    let Ok(mut buf) = free_rx.recv() else { return };
                    let take = left.min(chunk_bytes as u64) as usize;
                    let r = read_exact_at(vol, &mut buf[..take], pos).map(|_| (index, buf, take));
                    let failed = r.is_err();
                    if work_tx.send(r).is_err() || failed {
                        return;
                    }
                    index += take / rec_size as usize;
                    pos += take as u64;
                    left -= take as u64;
                    remaining -= take as u64;
                }
            }
        });

        for msg in work_rx {
            let (first, mut buf, take) = msg?;
            let recs_per_stripe = stripe_bytes / rec_size as usize;
            let stripes: Vec<StripeAcc> = pool.install(|| {
                buf[..take]
                    .par_chunks_mut(stripe_bytes)
                    .enumerate()
                    .map(|(si, stripe)| {
                        let mut acc = StripeAcc::default();
                        let thresh = top_threshold.load(Relaxed);
                        let is_top_full = top_full.load(Relaxed);
                        let base_idx = first + si * recs_per_stripe;
                        for (ri, rec) in stripe.chunks_exact_mut(rec_size as usize).enumerate() {
                            let Some(pr) = parse_record_raw(rec, sector) else { continue };
                            let idx = (base_idx + ri) as u32;
                            if pr.base != NO_BASE || pr.has_attr_list {
                                let name = pr
                                    .name_range
                                    .map(|(s, e, parent, ns)| (decode_utf16_le(&rec[s..e]), parent, ns));
                                acc.complex.push(ComplexPart {
                                    target: if pr.base == NO_BASE { idx } else { pr.base },
                                    is_base: pr.base == NO_BASE,
                                    is_dir: pr.is_dir,
                                    is_cloud: pr.is_cloud,
                                    name,
                                    size: pr.size,
                                    mtime: pr.mtime,
                                });
                            } else if pr.is_dir {
                                if let Some((s, e, parent, ns)) = pr.name_range {
                                    acc.dirs.push(ParsedDir {
                                        id: idx,
                                        parent,
                                        ns,
                                        name: decode_utf16_le(&rec[s..e]),
                                    });
                                }
                            } else if let Some((s, e, parent, _ns)) = pr.name_range {
                                let sz = if pr.is_cloud { 0 } else { pr.size.unwrap_or(0) };
                                add_ext_key(&mut acc.exts, ExtKey::from_utf16_le(&rec[s..e]), sz);
                                let pt = acc.parent_totals.entry(parent).or_default();
                                pt.0 = pt.0.saturating_add(sz);
                                pt.1 = pt.1.saturating_add(1);
                                if sz > thresh || !is_top_full {
                                    let fname = decode_utf16_le(&rec[s..e]).into_boxed_str();
                                    acc.top.push((sz, pr.mtime.unwrap_or(0), parent, fname));
                                }
                            }
                        }
                        acc
                    })
                    .collect()
            });

            for acc in stripes {
                merge_ext(&mut ext, acc.exts);
                for (parent, (sz, cnt)) in acc.parent_totals {
                    let pt = parent_totals.entry(parent).or_default();
                    pt.0 = pt.0.saturating_add(sz);
                    pt.1 = pt.1.saturating_add(cnt);
                }
                for d in acc.dirs {
                    push_dir(d.id, d.parent, d.ns, &d.name, &mut dir_map, &mut raw_dirs, &mut dir_names);
                }
                for c in acc.complex {
                    let entry = complex_map.entry(c.target).or_default();
                    if c.is_base {
                        entry.in_use = true;
                        entry.is_dir = c.is_dir;
                        entry.is_cloud = c.is_cloud;
                        if let Some(m) = c.mtime {
                            entry.mtime = m;
                        }
                    }
                    if let Some((name, parent, ns)) = c.name {
                        if entry.name.is_none() || (entry.ns == 2 && ns != 2) {
                            entry.name = Some(name);
                            entry.parent = parent;
                            entry.ns = ns;
                        }
                    }
                    if let Some(sz) = c.size {
                        entry.size = sz;
                    }
                }
                for item in acc.top {
                    if top_heap.len() < TOP_CANDIDATES {
                        top_heap.push(Reverse(item));
                    } else if top_heap.peek().is_some_and(|m| m.0 .0 < item.0) {
                        top_heap.pop();
                        top_heap.push(Reverse(item));
                    }
                }
            }
            if top_heap.len() >= TOP_CANDIDATES {
                if let Some(min_sz) = top_heap.peek().map(|m| m.0 .0) {
                    top_threshold.store(min_sz, Relaxed);
                    top_full.store(true, Relaxed);
                }
            }

            p.inc_done((take as u64) / rec_size);
            let _ = free_tx.send(buf);
        }
        Ok(())
    })?;

    if p.is_cancelled() {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
    }

    for (id, c) in complex_map {
        if !c.in_use {
            continue;
        }
        let Some(name) = c.name else { continue };
        if c.is_dir {
            push_dir(id, c.parent, c.ns, &name, &mut dir_map, &mut raw_dirs, &mut dir_names);
        } else {
            let sz = if c.is_cloud { 0 } else { c.size };
            add_ext_key(&mut ext, ExtKey::from_name(&name), sz);
            let pt = parent_totals.entry(c.parent).or_default();
            pt.0 = pt.0.saturating_add(sz);
            pt.1 = pt.1.saturating_add(1);
            if top_heap.len() < TOP_CANDIDATES || top_heap.peek().is_some_and(|m| m.0 .0 < sz) {
                if top_heap.len() >= TOP_CANDIDATES {
                    top_heap.pop();
                }
                top_heap.push(Reverse((sz, c.mtime, c.parent, name.into_boxed_str())));
            }
        }
    }

    for (parent_mft, (sz, cnt)) in parent_totals {
        if let Some(&dir_idx) = dir_map.get(&parent_mft) {
            let d = &mut raw_dirs[dir_idx as usize];
            d.own_size = d.own_size.saturating_add(sz);
            d.own_files = d.own_files.saturating_add(cnt);
        }
    }

    let root_name = format!("{letter}:\\");
    let top_candidates: Vec<_> = top_heap.into_iter().map(|Reverse(x)| x).collect();
    let (mut tree, top_files) = build_scan_tree(root_name.clone(), &dir_map, &raw_dirs, &dir_names, top_candidates)?;
    tree.shrink_to_fit();
    drop(dir_map);
    drop(raw_dirs);
    drop(dir_names);

    p.add_items(tree.root().file_count as u64);
    p.add_bytes(tree.root().size);
    let res = scan::finish(PathBuf::from(root_name), tree, ext, top_files, 0, start.elapsed(), ScanMethod::Mft, false);
    crate::walker::trim_heap();
    Ok(res)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_record(flags: u16, attrs: &[Vec<u8>]) -> Vec<u8> {
        let mut rec = vec![0u8; 1024];
        rec[0..4].copy_from_slice(b"FILE");
        rec[4..6].copy_from_slice(&0x30u16.to_le_bytes()); // usa offset
        rec[6..8].copy_from_slice(&3u16.to_le_bytes()); // usa count (1 + 2 sectors)
        rec[0x14..0x16].copy_from_slice(&0x38u16.to_le_bytes()); // first attr
        rec[0x16..0x18].copy_from_slice(&flags.to_le_bytes());
        // Fixup USN
        rec[0x30..0x32].copy_from_slice(&[0x11, 0x22]);
        rec[510..512].copy_from_slice(&[0x11, 0x22]);
        rec[1022..1024].copy_from_slice(&[0x11, 0x22]);

        let mut off = 0x38usize;
        for a in attrs {
            rec[off..off + a.len()].copy_from_slice(a);
            off += a.len();
        }
        rec[off..off + 4].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        rec
    }

    fn attr_std_info(file_attrs: u32) -> Vec<u8> {
        let mut a = vec![0u8; 0x18 + 0x24];
        let alen = a.len() as u32;
        a[0..4].copy_from_slice(&0x10u32.to_le_bytes());
        a[4..8].copy_from_slice(&alen.to_le_bytes());
        a[0x14..0x16].copy_from_slice(&0x18u16.to_le_bytes());
        a[0x18 + 0x20..0x18 + 0x24].copy_from_slice(&file_attrs.to_le_bytes());
        a
    }

    fn attr_nonres_data(flags: u16, runs_off: u16, comp_unit: u16, data_size: u64, compressed_size: u64) -> Vec<u8> {
        let mut a = vec![0u8; 0x50];
        let alen = a.len() as u32;
        a[0..4].copy_from_slice(&0x80u32.to_le_bytes());
        a[4..8].copy_from_slice(&alen.to_le_bytes());
        a[8] = 1; // non-resident
        a[0x0C..0x0E].copy_from_slice(&flags.to_le_bytes());
        a[0x20..0x22].copy_from_slice(&runs_off.to_le_bytes());
        a[0x22..0x24].copy_from_slice(&comp_unit.to_le_bytes());
        a[0x30..0x38].copy_from_slice(&data_size.to_le_bytes());
        a[0x40..0x48].copy_from_slice(&compressed_size.to_le_bytes());
        a
    }

    #[test]
    fn run_list_decoding() {
        // 0x21: 1 length byte, 2 offset bytes. len=0x18, lcn=0x5634
        // then 0x11: len=0x10, offset=-1 (0xFF) -> lcn 0x5633
        let data = [0x21, 0x18, 0x34, 0x56, 0x11, 0x10, 0xFF, 0x00];
        assert_eq!(parse_runs(&data).unwrap(), vec![(0x5634, 0x18), (0x5633, 0x10)]);
    }

    #[test]
    fn fixup_detects_torn_writes() {
        let mut rec = vec![0u8; 1024];
        rec[4] = 0x30; // usa offset
        rec[6] = 3; // usa count (1 + 2 sectors)
        rec[0x30] = 0xAB;
        rec[0x31] = 0xCD;
        rec[0x32] = 1;
        rec[0x33] = 2;
        rec[0x34] = 3;
        rec[0x35] = 4;
        rec[510] = 0xAB;
        rec[511] = 0xCD;
        rec[1022] = 0xAB;
        rec[1023] = 0xCD;
        let mut ok = rec.clone();
        assert!(apply_fixup(&mut ok, 512));
        assert_eq!(&ok[510..512], &[1, 2]);
        assert_eq!(&ok[1022..1024], &[3, 4]);
        rec[1023] = 0;
        assert!(!apply_fixup(&mut rec, 512));
    }

    #[test]
    fn sparse_compression_unit_zero_uses_data_size() {
        // Bug 2a: sparse flag (0x8000) with comp_unit=0 and runs_off=0x40 has data runs at 0x40, NOT compressed_size!
        let bad_garbage = 0xDEAD_BEEF_CAFE_BABEu64;
        let a = attr_nonres_data(0x8000, 0x40, 0, 4096, bad_garbage);
        let mut rec = make_record(1, &[a]);
        let pr = parse_record_raw(&mut rec, 512).unwrap();
        assert_eq!(pr.size, Some(4096));

        // Real compressed/sparse with comp_unit > 0 and runs_off >= 0x48 uses compressed_size at 0x40.
        let a2 = attr_nonres_data(0x8001, 0x48, 4, 8192, 1024);
        let mut rec2 = make_record(1, &[a2]);
        let pr2 = parse_record_raw(&mut rec2, 512).unwrap();
        assert_eq!(pr2.size, Some(1024));
    }

    #[test]
    fn cloud_attributes_detected() {
        // Bug 2b: CLOUD_ATTRS in $STANDARD_INFORMATION marks placeholder as cloud-only.
        let std = attr_std_info(CLOUD_ATTRS);
        let data = attr_nonres_data(0, 0x40, 0, 123_456, 0);
        let mut rec = make_record(1, &[std, data]);
        let pr = parse_record_raw(&mut rec, 512).unwrap();
        assert!(pr.is_cloud);
    }

    #[test]
    fn truncated_resident_data_does_not_panic() {
        // Bug 2c: resident $DATA with len == 16 must not panic.
        let mut a = vec![0u8; 16];
        a[0..4].copy_from_slice(&0x80u32.to_le_bytes());
        a[4..8].copy_from_slice(&16u32.to_le_bytes());
        let mut rec = make_record(1, &[a]);
        let pr = parse_record_raw(&mut rec, 512).unwrap();
        assert_eq!(pr.size, None);
    }

    #[test]
    fn synthetic_tree_build_rolls_up_sizes_and_sorts() {
        let mut dir_map = FxHashMap::default();
        let mut raw_dirs = Vec::new();
        let mut dir_names = Vec::new();
        push_dir(ROOT_RECORD, ROOT_RECORD, 1, ".", &mut dir_map, &mut raw_dirs, &mut dir_names);
        push_dir(10, ROOT_RECORD, 1, "small", &mut dir_map, &mut raw_dirs, &mut dir_names);
        push_dir(20, ROOT_RECORD, 1, "big", &mut dir_map, &mut raw_dirs, &mut dir_names);
        push_dir(30, 20, 1, "nested", &mut dir_map, &mut raw_dirs, &mut dir_names);

        raw_dirs[dir_map[&ROOT_RECORD] as usize].own_size = 100;
        raw_dirs[dir_map[&ROOT_RECORD] as usize].own_files = 1;
        raw_dirs[dir_map[&10] as usize].own_size = 200;
        raw_dirs[dir_map[&10] as usize].own_files = 2;
        raw_dirs[dir_map[&30] as usize].own_size = 5000;
        raw_dirs[dir_map[&30] as usize].own_files = 3;

        let top = vec![(5000, 100, 30, "video.mkv".into())];
        let (tree, top_files) = build_scan_tree("C:\\".into(), &dir_map, &raw_dirs, &dir_names, top).unwrap();
        assert_eq!(tree.root().size, 5300);
        assert_eq!(tree.root().file_count, 6);
        let children: Vec<u32> = tree.children(0).collect();
        assert_eq!(children.len(), 2);
        assert_eq!(tree.name(children[0]), "big");
        assert_eq!(tree.dir(children[0]).size, 5000);
        assert_eq!(tree.name(children[1]), "small");
        assert_eq!(top_files[0].path, PathBuf::from(r"C:\big\nested\video.mkv"));
    }
}
