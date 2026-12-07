//! Installers, archives and disk images on every local drive. These are user
//! files, not junk: the GUI lets the user review them and they go to the
//! Recycle Bin by default.

use crate::walker::{io_pool, join, list_dir, long_path, short_path};
use crate::{safety, Progress};
use rayon::prelude::*;
use std::path::PathBuf;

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
fn is_onedrive_dir(path: &str, name: &str, roots: &[String]) -> bool {
    name.to_lowercase().starts_with("onedrive") || roots.iter().any(|r| *r == safety::norm(&short_path(path)))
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

fn ext(name: &str) -> String {
    name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default()
}

/// Classify a file by name. `in_downloads`: the file is inside a Downloads folder.
pub fn classify(name: &str, in_downloads: bool) -> Option<Kind> {
    let lower = name.to_ascii_lowercase();
    match ext(name).as_str() {
        "msi" | "msix" | "msixbundle" | "appx" | "appxbundle" => Some(Kind::Installer),
        "exe" if in_downloads || lower.contains("setup") || lower.contains("install") => Some(Kind::Installer),
        "zip" | "rar" | "7z" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "zst" => Some(Kind::Archive),
        "iso" | "img" => Some(Kind::DiskImage),
        _ => None,
    }
}

fn skip_dir(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    SKIP_DIRS.contains(&lower.as_str())
}

/// Where we are while walking.
#[derive(Clone, Copy, Default)]
struct Flags {
    downloads: bool,
    onedrive: bool,
}

fn walk(dir: String, flags: Flags, od_roots: &[String], p: &Progress) -> Vec<Leftover> {
    if p.is_cancelled() || safety::is_system_dir(&short_path(&dir)) {
        return Vec::new();
    }
    let Ok(entries) = list_dir(&dir) else { return Vec::new() };
    let mut out = Vec::new();
    let mut subdirs = Vec::new();
    for e in entries {
        if e.is_dir {
            if !e.link && !skip_dir(&e.name) {
                let path = join(&dir, &e.name);
                let child = Flags {
                    downloads: flags.downloads || e.name.eq_ignore_ascii_case("downloads"),
                    onedrive: flags.onedrive || is_onedrive_dir(&path, &e.name, od_roots),
                };
                subdirs.push((path, child));
            }
        } else if !e.link && !e.cloud && e.size >= MIN_SIZE {
            p.add_items(1);
            if let Some(kind) = classify(&e.name, flags.downloads) {
                p.add_bytes(e.size);
                out.push(Leftover {
                    path: short_path(&join(&dir, &e.name)),
                    size: e.size,
                    modified: e.modified,
                    kind,
                    onedrive: flags.onedrive,
                });
            }
        }
    }
    if p.items() % 64 == 0 {
        p.set_message(short_path(&dir).display().to_string());
    }
    let nested: Vec<Leftover> =
        subdirs.into_par_iter().flat_map_iter(|(d, f)| walk(d, f, od_roots, p)).collect();
    out.extend(nested);
    out
}

/// Search the given roots (usually every fixed drive, e.g. `C:\`).
pub fn scan(roots: &[PathBuf], p: &Progress) -> Vec<Leftover> {
    let od = onedrive_roots();
    let mut all: Vec<Leftover> = io_pool().install(|| {
        roots.par_iter().flat_map_iter(|r| walk(long_path(r), Flags::default(), &od, p)).collect()
    });
    all.sort_by(|a, b| b.size.cmp(&a.size));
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
