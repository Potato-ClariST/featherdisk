//! Whole-drive scan by reading the NTFS Master File Table directly from the
//! volume (like WizTree). Needs administrator rights. Any surprise in the
//! on-disk structures returns an error and the caller falls back to the walker.

use crate::scan::{self, add_ext, DirNode, ExtMap, FileItem, ScanMethod, ScanResult};
use crate::win::filetime_to_unix;
use crate::Progress;
use rayon::prelude::*;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::path::PathBuf;
use std::sync::mpsc::sync_channel;
use std::time::Instant;

const ROOT_RECORD: usize = 5;
const NO_BASE: u32 = u32::MAX;
const CHUNK: u64 = 8 << 20;

fn bad(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}

fn u16_at(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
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
    if rec.len() < 8 {
        return false;
    }
    let off = u16_at(rec, 4) as usize;
    let count = u16_at(rec, 6) as usize;
    if count < 2 || off + count * 2 > rec.len() {
        return false;
    }
    let usn = [rec[off], rec[off + 1]];
    for i in 1..count {
        let pos = i * sector - 2;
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
        // sign-extend
        let shift = 64 - 8 * off_size as u32;
        off = (off << shift) >> shift;
        i += off_size;
        lcn += off;
        if lcn < 0 {
            return Err(bad("bad lcn"));
        }
        runs.push((lcn as u64, len));
    }
    Ok(runs)
}

#[derive(Default)]
struct Parsed {
    in_use: bool,
    is_dir: bool,
    base: u32,
    name: Option<(Box<str>, u32, u8)>,
    size: Option<u64>,
    mtime: Option<u64>,
}

/// Walk a FILE record's attributes. Returns None for unused / invalid records.
fn parse_record(rec: &mut [u8], sector: usize) -> Option<Parsed> {
    if rec.len() < 0x30 || &rec[0..4] != b"FILE" || !apply_fixup(rec, sector) {
        return None;
    }
    let flags = u16_at(rec, 0x16);
    if flags & 1 == 0 {
        return None;
    }
    let base = u64_at(rec, 0x20) & 0xFFFF_FFFF_FFFF;
    let mut p = Parsed {
        in_use: true,
        is_dir: flags & 2 != 0,
        base: if base == 0 { NO_BASE } else { base.min(NO_BASE as u64 - 1) as u32 },
        ..Default::default()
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
            // $STANDARD_INFORMATION: modification time
            0x10 if !non_resident && len >= 0x18 => {
                let v = u16_at(a, 0x14) as usize;
                if v + 16 <= len {
                    p.mtime = Some(filetime_to_unix(u64_at(a, v + 8)));
                }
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
                        let replace = match &p.name {
                            None => true,
                            Some((_, _, old)) => *old == 2 && ns != 2,
                        };
                        if replace {
                            let units: Vec<u16> = a[v + 0x42..end].chunks_exact(2).map(|c| u16_at(c, 0)).collect();
                            p.name = Some((String::from_utf16_lossy(&units).into(), parent, ns));
                        }
                    }
                }
            }
            // unnamed $DATA: file size
            0x80 if name_len == 0 => {
                if !non_resident {
                    p.size = Some(u32_at(a, 0x10) as u64);
                } else if len >= 0x38 && u64_at(a, 0x10) == 0 {
                    // Compressed / sparse (incl. cloud placeholders): count the
                    // clusters really allocated, like the walker does.
                    let flags = u16_at(a, 0x0C);
                    p.size = Some(if flags & 0x8001 != 0 && len >= 0x48 { u64_at(a, 0x40) } else { u64_at(a, 0x30) });
                }
            }
            _ => {}
        }
        off += len;
    }
    Some(p)
}

#[derive(Default, Clone)]
struct Rec {
    name: Option<Box<str>>,
    parent: u32,
    ns: u8,
    in_use: bool,
    is_dir: bool,
    size: u64,
    mtime: u64,
}

impl Rec {
    fn merge_name(&mut self, name: Box<str>, parent: u32, ns: u8) {
        if self.name.is_none() || (self.ns == 2 && ns != 2) {
            self.name = Some(name);
            self.parent = parent;
            self.ns = ns;
        }
    }
}

pub fn scan_volume(letter: char, p: &Progress) -> io::Result<ScanResult> {
    let start = Instant::now();
    let vol = OpenOptions::new()
        .read(true)
        .share_mode(7) // read | write | delete
        .open(format!(r"\\.\{letter}:"))?;
    let mut boot = [0u8; 512];
    read_exact_at(&vol, &mut boot, 0)?;
    if &boot[3..11] != b"NTFS    " {
        return Err(bad("not NTFS"));
    }
    let sector = u16_at(&boot, 0x0B) as usize;
    let cluster = sector as u64 * boot[0x0D] as u64;
    let mft_lcn = u64_at(&boot, 0x30);
    let cpr = boot[0x40] as i8;
    let rec_size = if cpr > 0 { cpr as u64 * cluster } else { 1u64 << (-cpr as u32) };
    if sector < 256 || cluster == 0 || !(256..=65536).contains(&rec_size) {
        return Err(bad("unexpected geometry"));
    }

    // Record 0 is $MFT itself; its $DATA run list tells us where the table lives.
    let mut rec0 = vec![0u8; rec_size as usize];
    read_exact_at(&vol, &mut rec0, mft_lcn * cluster)?;
    if &rec0[0..4] != b"FILE" || !apply_fixup(&mut rec0, sector) {
        return Err(bad("bad $MFT record"));
    }
    let (runs, mft_size) = {
        let mut off = u16_at(&rec0, 0x14) as usize;
        let mut found = None;
        while off + 16 <= rec0.len() {
            let ty = u32_at(&rec0, off);
            let len = u32_at(&rec0, off + 4) as usize;
            if ty == 0xFFFF_FFFF || len < 16 || off + len > rec0.len() {
                break;
            }
            if ty == 0x80 && rec0[off + 9] == 0 && rec0[off + 8] != 0 {
                let a = &rec0[off..off + len];
                let runs_off = u16_at(a, 0x20) as usize;
                found = Some((parse_runs(&a[runs_off..])?, u64_at(a, 0x30)));
                break;
            }
            off += len;
        }
        found.ok_or_else(|| bad("no $MFT data"))?
    };
    let covered: u64 = runs.iter().map(|r| r.1 * cluster).sum();
    if covered < mft_size {
        // $MFT's own run list continues in an extension record: rare, not handled.
        return Err(bad("fragmented $MFT"));
    }
    let n = (mft_size / rec_size) as usize;
    let mut recs: Vec<Rec> = vec![Rec::default(); n];
    p.set_total(n as u64);
    p.set_message(format!("{letter}:\\ $MFT"));

    // Reader thread streams chunks while this thread parses them in parallel.
    let (tx, rx) = sync_channel::<io::Result<(usize, Vec<u8>)>>(3);
    let pool = crate::walker::io_pool();
    std::thread::scope(|s| -> io::Result<()> {
        let vol = &vol;
        let runs = &runs;
        s.spawn(move || {
            let mut index = 0usize;
            let mut remaining = mft_size;
            for &(lcn, clusters) in runs {
                let mut pos = lcn * cluster;
                let mut left = (clusters * cluster).min(remaining);
                while left > 0 {
                    if p.is_cancelled() {
                        return;
                    }
                    let take = left.min(CHUNK);
                    let mut buf = vec![0u8; take as usize];
                    let r = read_exact_at(vol, &mut buf, pos).map(|_| (index, buf));
                    let failed = r.is_err();
                    if tx.send(r).is_err() || failed {
                        return;
                    }
                    index += (take / rec_size) as usize;
                    pos += take;
                    left -= take;
                    remaining -= take;
                }
            }
        });
        for msg in rx {
            let (first, mut buf) = msg?;
            let parsed: Vec<(usize, Parsed)> = pool.install(|| {
                buf.par_chunks_mut(rec_size as usize)
                    .enumerate()
                    .filter_map(|(i, r)| parse_record(r, sector).map(|pr| (first + i, pr)))
                    .collect()
            });
            let count = buf.len() as u64 / rec_size;
            for (idx, pr) in parsed {
                let target = if pr.base == NO_BASE { idx } else { pr.base as usize };
                let Some(r) = recs.get_mut(target) else { continue };
                if pr.base == NO_BASE {
                    r.in_use = pr.in_use;
                    r.is_dir = pr.is_dir;
                    if let Some(m) = pr.mtime {
                        r.mtime = m;
                    }
                }
                if let Some((name, parent, ns)) = pr.name {
                    r.merge_name(name, parent, ns);
                }
                if let Some(sz) = pr.size {
                    r.size = sz;
                }
            }
            p.inc_done(count);
        }
        Ok(())
    })?;
    if p.is_cancelled() {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
    }
    if n <= ROOT_RECORD || !recs[ROOT_RECORD].is_dir {
        return Err(bad("no root directory"));
    }

    // Children lists in CSR form: offsets[i]..offsets[i+1] into `kids`.
    let valid = |i: usize, r: &Rec| -> bool {
        i != ROOT_RECORD
            && r.in_use
            && r.name.is_some()
            && (r.parent as usize) < n
            && recs[r.parent as usize].in_use
            && recs[r.parent as usize].is_dir
    };
    let mut offsets = vec![0u32; n + 1];
    for (i, r) in recs.iter().enumerate() {
        if valid(i, r) {
            offsets[r.parent as usize + 1] += 1;
        }
    }
    for i in 0..n {
        offsets[i + 1] += offsets[i];
    }
    let mut fill = offsets.clone();
    let mut kids = vec![0u32; offsets[n] as usize];
    for (i, r) in recs.iter().enumerate() {
        if valid(i, r) {
            let slot = &mut fill[r.parent as usize];
            kids[*slot as usize] = i as u32;
            *slot += 1;
        }
    }

    struct Builder<'a> {
        recs: Vec<Rec>,
        offsets: &'a [u32],
        kids: &'a [u32],
        visited: Vec<bool>,
        ext: ExtMap,
        files: u64,
        bytes: u64,
    }
    impl Builder<'_> {
        fn build(&mut self, idx: usize, name: Box<str>, depth: u32) -> DirNode {
            let mut node = DirNode::new(name);
            self.visited[idx] = true;
            let mut files = Vec::new();
            let mut dirs = Vec::new();
            for k in self.offsets[idx]..self.offsets[idx + 1] {
                let c = self.kids[k as usize] as usize;
                if self.visited[c] {
                    continue;
                }
                let name = self.recs[c].name.take().unwrap_or_default();
                if self.recs[c].is_dir {
                    if depth < 4096 {
                        dirs.push(self.build(c, name, depth + 1));
                    }
                } else {
                    self.visited[c] = true;
                    let r = &self.recs[c];
                    add_ext(&mut self.ext, &name, r.size);
                    self.files += 1;
                    self.bytes += r.size;
                    files.push(FileItem { name, size: r.size, modified: r.mtime });
                }
            }
            node.add_files(files);
            node.add_dirs(dirs);
            node
        }
    }
    let mut b = Builder { recs, offsets: &offsets, kids: &kids, visited: vec![false; n], ext: ExtMap::new(), files: 0, bytes: 0 };
    let root_name = format!("{letter}:\\");
    let root = b.build(ROOT_RECORD, root_name.clone().into(), 0);
    p.add_items(b.files);
    p.add_bytes(b.bytes);
    Ok(scan::finish(PathBuf::from(root_name), root, b.ext, 0, start.elapsed(), ScanMethod::Mft, false))
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
