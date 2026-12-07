//! Installers, archives and disk images on every local drive. These are user
//! files, not junk: the GUI lets the user review them and they go to the
//! Recycle Bin by default.

use crate::walker::{io_pool, long_path_wide, short_path_wide, visit_dir_wide};
use crate::{safety, Progress};
use rayon::prelude::*;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Smaller files are not worth listing.
pub const MIN_SIZE: u64 = 1 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Installer,
    Archive,
    DiskImage,
}

impl Kind {
    pub const ALL: [Kind; 3] = [Kind::Installer, Kind::Archive, Kind::DiskImage];
}

#[derive(Clone, Debug)]
pub struct Leftover {
    pub path: PathBuf,
    pub size: u64,
    /// Unix seconds.
    pub modified: u64,
    pub kind: Kind,
    /// Inside a OneDrive folder: deleting it also deletes the cloud copy.
    pub onedrive: bool,
}

/// OneDrive roots from the environment (personal and work / school).
fn onedrive_roots() -> Vec<String> {
    ["OneDrive", "OneDriveConsumer", "OneDriveCommercial"]
        .iter()
        .filter_map(std::env::var_os)
        .map(|v| safety::norm(std::path::Path::new(&v)))
        .collect()
}

/// A folder is a OneDrive folder when it is one of the configured roots or
/// is named like one ("OneDrive", "OneDrive - Company").
fn is_onedrive_dir(path: &std::path::Path, name: &str, roots: &[String]) -> bool {
    name.len() >= 8 && name.as_bytes()[..8].eq_ignore_ascii_case(b"onedrive")
        || (!roots.is_empty() && {
            let n = safety::norm(path);
            roots.iter().any(|r| *r == n)
        })
}

/// Folder names never searched: system, app data, game libraries and
/// developer caches, where archives are part of an installed program.
const SKIP_DIRS: &[&str] = &[
    "windows",
    "program files",
    "program files (x86)",
    "programdata",
    "appdata",
    "$recycle.bin",
    "system volume information",
    "recovery",
    "$windows.~bt",
    "$windows.~ws",
    "$winreagent",
    "windows.old",
    "msocache",
    "windowsapps",
    "wpsystem",
    "steamapps",
    "steamlibrary",
    "epic games",
    "riot games",
    "gog games",
    "gog galaxy",
    "xboxgames",
    "ea games",
    "ubisoft",
    "battle.net",
    "node_modules",
    ".git",
    ".svn",
    ".cargo",
    ".rustup",
    ".gradle",
    ".m2",
    ".nuget",
    ".npm",
    ".conda",
    "anaconda3",
    "miniconda3",
    ".vscode",
    ".cache",
    "site-packages",
];

#[inline]
fn contains_ascii_ci(haystack: &str, needle: &[u8]) -> bool {
    haystack.as_bytes().windows(needle.len()).any(|w| w.eq_ignore_ascii_case(needle))
}

/// Classify a file by name. `in_downloads`: the file is inside a Downloads folder.
pub fn classify(name: &str, in_downloads: bool) -> Option<Kind> {
    let (_, ext) = name.rsplit_once('.')?;
    if ext.eq_ignore_ascii_case("msi")
        || ext.eq_ignore_ascii_case("msix")
        || ext.eq_ignore_ascii_case("msixbundle")
        || ext.eq_ignore_ascii_case("appx")
        || ext.eq_ignore_ascii_case("appxbundle")
    {
        return Some(Kind::Installer);
    }
    if ext.eq_ignore_ascii_case("exe") {
        return (in_downloads || contains_ascii_ci(name, b"setup") || contains_ascii_ci(name, b"install"))
            .then_some(Kind::Installer);
    }
    if ["zip", "rar", "7z", "tar", "gz", "tgz", "bz2", "xz", "zst"]
        .iter()
        .any(|e| ext.eq_ignore_ascii_case(e))
    {
        return Some(Kind::Archive);
    }
    if ext.eq_ignore_ascii_case("iso") || ext.eq_ignore_ascii_case("img") {
        return Some(Kind::DiskImage);
    }
    None
}

#[inline]
fn skip_dir(name: &str) -> bool {
    SKIP_DIRS.iter().any(|s| name.eq_ignore_ascii_case(s))
}

/// Where we are while walking.
#[derive(Clone, Copy, Default)]
struct Flags {
    downloads: bool,
    onedrive: bool,
}

fn walk(dir_wide: &mut Vec<u16>, flags: Flags, od_roots: &[String], p: &Progress, dirs: &AtomicU64) -> Vec<Leftover> {
    if p.is_cancelled() {
        return Vec::new();
    }
    let short = short_path_wide(dir_wide, None);
    if safety::is_system_dir(&short) {
        return Vec::new();
    }
    if dirs.fetch_add(1, Relaxed) % 256 == 0 {
        p.set_message(short.display().to_string());
    }

    let mut out = Vec::new();
    let mut subdirs: Vec<(Vec<u16>, Flags)> = Vec::new();
    let mut seen_items = 0u64;
    let res = visit_dir_wide(dir_wide, |e, dw| {
        if e.is_dir {
            if !e.link {
                let name = String::from_utf16_lossy(e.name_wide);
                if !skip_dir(&name) {
                    let child_path = short_path_wide(dw, Some(e.name_wide));
                    let child = Flags {
                        downloads: flags.downloads || name.eq_ignore_ascii_case("downloads"),
                        onedrive: flags.onedrive || is_onedrive_dir(&child_path, &name, od_roots),
                    };
                    subdirs.push((e.name_wide.to_vec(), child));
                }
            }
        } else if !e.link && !e.cloud && e.size >= MIN_SIZE {
            seen_items += 1;
            let name = String::from_utf16_lossy(e.name_wide);
            if let Some(kind) = classify(&name, flags.downloads) {
                p.add_bytes(e.size);
                out.push(Leftover {
                    path: short_path_wide(dw, Some(e.name_wide)),
                    size: e.size,
                    modified: e.modified,
                    kind,
                    onedrive: flags.onedrive,
                });
            }
        }
    });
    if res.is_err() {
        return out;
    }
    if seen_items > 0 {
        p.add_items(seen_items);
    }

    if subdirs.len() == 1 {
        let (sub, child_flags) = subdirs.pop().unwrap();
        let orig = dir_wide.len();
        if dir_wide.last() != Some(&(b'\\' as u16)) {
            dir_wide.push(b'\\' as u16);
        }
        dir_wide.extend_from_slice(&sub);
        out.extend(walk(dir_wide, child_flags, od_roots, p, dirs));
        dir_wide.truncate(orig);
    } else if !subdirs.is_empty() {
        let base = dir_wide.as_slice();
        let nested: Vec<Leftover> = subdirs
            .into_par_iter()
            .flat_map_iter(|(sub, child_flags)| {
                let mut child_wide = Vec::with_capacity(base.len() + 1 + sub.len());
                child_wide.extend_from_slice(base);
                if child_wide.last() != Some(&(b'\\' as u16)) {
                    child_wide.push(b'\\' as u16);
                }
                child_wide.extend_from_slice(&sub);
                walk(&mut child_wide, child_flags, od_roots, p, dirs)
            })
            .collect();
        out.extend(nested);
    }
    out
}

/// Search the given roots (usually every fixed drive, e.g. `C:\`).
pub fn scan(roots: &[PathBuf], p: &Progress) -> Vec<Leftover> {
    let od = onedrive_roots();
    let dirs = AtomicU64::new(0);
    let mut all: Vec<Leftover> = io_pool().install(|| {
        roots
            .par_iter()
            .flat_map_iter(|r| {
                let mut w = long_path_wide(r);
                walk(&mut w, Flags::default(), &od, p, &dirs)
            })
            .collect()
    });
    all.sort_by(|a, b| b.size.cmp(&a.size));
    crate::walker::trim_heap();
    all
}

/// Roots of every local drive (fixed and USB).
pub fn all_drive_roots() -> Vec<PathBuf> {
    crate::drives::list().iter().map(|d| PathBuf::from(d.root())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn classifies() {
        assert_eq!(classify("Foo.MSI", false), Some(Kind::Installer));
        assert_eq!(classify("app-setup-x64.exe", false), Some(Kind::Installer));
        assert_eq!(classify("game.exe", false), None);
        assert_eq!(classify("game.exe", true), Some(Kind::Installer));
        assert_eq!(classify("photos.zip", false), Some(Kind::Archive));
        assert_eq!(classify("linux.iso", false), Some(Kind::DiskImage));
        assert_eq!(classify("notes.txt", false), None);
    }

    #[test]
    fn finds_files_and_skips_app_folders() {
        let d = tempfile::tempdir().unwrap();
        let big = vec![0u8; (MIN_SIZE + 1) as usize];
        fs::create_dir_all(d.path().join("Downloads")).unwrap();
        fs::create_dir_all(d.path().join("node_modules/pkg")).unwrap();
        fs::create_dir_all(d.path().join("Games/steamapps")).unwrap();
        fs::write(d.path().join("Downloads/tool.exe"), &big).unwrap();
        fs::write(d.path().join("backup.zip"), &big).unwrap();
        fs::write(d.path().join("tiny.zip"), b"x").unwrap();
        fs::write(d.path().join("node_modules/pkg/x.tgz"), &big).unwrap();
        fs::write(d.path().join("Games/steamapps/data.zip"), &big).unwrap();
        fs::create_dir_all(d.path().join("OneDrive - Contoso/Docs")).unwrap();
        fs::write(d.path().join("OneDrive - Contoso/Docs/shared.zip"), &big).unwrap();
        let found = scan(&[d.path().to_path_buf()], &Progress::new());
        let mut names: Vec<_> =
            found.iter().map(|f| f.path.file_name().unwrap().to_string_lossy().into_owned()).collect();
        names.sort();
        assert_eq!(names, ["backup.zip", "shared.zip", "tool.exe"]);
        let od: Vec<_> = found.iter().filter(|f| f.onedrive).map(|f| f.path.file_name().unwrap()).collect();
        assert_eq!(od, ["shared.zip"]);
    }
}
