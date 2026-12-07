//! Deleting files: permanent for junk, Recycle Bin (by default) for user files.
//! Every deletion is appended to a log under %LOCALAPPDATA%\TurboDiskCleaner\logs.

use crate::safety;
use crate::Progress;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UserDeleteMode {
    RecycleBin,
    Permanent,
}

fn denied() -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, "protected path")
}

/// Remove a file, clearing the read-only attribute if needed.
pub fn remove_file_force(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            let meta = fs::symlink_metadata(path)?;
            let mut perm = meta.permissions();
            if perm.readonly() {
                #[allow(clippy::permissions_set_readonly_false)]
                perm.set_readonly(false);
                fs::set_permissions(path, perm)?;
                fs::remove_file(path)
            } else {
                Err(e)
            }
        }
        r => r,
    }
}

/// Delete one junk file, only if it lies inside one of `roots`.
pub fn remove_junk_file(path: &Path, roots: &[PathBuf]) -> io::Result<()> {
    if !safety::junk_allowed(path, roots) {
        return Err(denied());
    }
    remove_file_force(path)
}

/// Delete one junk file using pre-normalised `norm_roots`.
pub fn remove_junk_file_norm(path: &Path, norm_roots: &[String]) -> io::Result<()> {
    if !safety::junk_allowed_norm(path, norm_roots) {
        return Err(denied());
    }
    remove_file_force(path)
}

#[derive(Default, Debug)]
pub struct UserDeleteReport {
    pub deleted: Vec<PathBuf>,
    pub failed: Vec<(PathBuf, String)>,
}

/// Delete files the user selected (large files, duplicates).
pub fn delete_user_files(paths: &[PathBuf], mode: UserDeleteMode, p: &Progress) -> UserDeleteReport {
    let mut report = UserDeleteReport::default();
    let mut ok: Vec<PathBuf> = Vec::new();
    for path in paths {
        match safety::user_delete_allowed(path) {
            Ok(()) if path.is_file() => ok.push(path.clone()),
            Ok(()) => report.failed.push((path.clone(), "not a file".into())),
            Err(why) => report.failed.push((path.clone(), why.into())),
        }
    }
    p.set_total(ok.len() as u64);
    match mode {
        UserDeleteMode::Permanent => {
            for path in ok {
                if p.is_cancelled() {
                    break;
                }
                match remove_file_force(&path) {
                    Ok(()) => report.deleted.push(path),
                    Err(e) => report.failed.push((path, e.to_string())),
                }
                p.inc_done(1);
            }
        }
        UserDeleteMode::RecycleBin => {
            // The shell is much faster with batches than with one call per file.
            for chunk in ok.chunks(100) {
                if p.is_cancelled() {
                    break;
                }
                if trash::delete_all(chunk).is_ok() {
                    report.deleted.extend(chunk.iter().cloned());
                } else {
                    for path in chunk {
                        match trash::delete(path) {
                            Ok(()) => report.deleted.push(path.clone()),
                            Err(e) => report.failed.push((path.clone(), e.to_string())),
                        }
                    }
                }
                p.inc_done(chunk.len() as u64);
            }
        }
    }
    let how = if mode == UserDeleteMode::RecycleBin { "recycle" } else { "delete" };
    log(how, report.deleted.iter().map(|p| p.display().to_string()));
    report
}

pub fn log_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("TurboDiskCleaner").join("logs")
}

/// Append deleted paths to a per-run log file. Logging failures are ignored.
pub fn log(kind: &str, lines: impl Iterator<Item = String>) {
    let dir = log_dir();
    if fs::create_dir_all(&dir).is_err() {
        return;
    }
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let Ok(f) = fs::OpenOptions::new().create(true).append(true).open(dir.join(format!("{kind}-{secs}.log"))) else {
        return;
    };
    let mut w = io::BufWriter::new(f);
    for line in lines {
        let _ = writeln!(w, "{line}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn junk_delete_refuses_outside_root() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("cache");
        fs::create_dir(&root).unwrap();
        let inside = root.join("a.tmp");
        let outside = dir.path().join("keep.txt");
        fs::write(&inside, b"x").unwrap();
        fs::write(&outside, b"x").unwrap();
        assert!(remove_junk_file(&outside, &[root.clone()]).is_err());
        assert!(outside.exists());
        remove_junk_file(&inside, &[root]).unwrap();
        assert!(!inside.exists());
    }

    #[test]
    fn removes_read_only() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("ro.txt");
        fs::write(&f, b"x").unwrap();
        let mut perm = fs::metadata(&f).unwrap().permissions();
        perm.set_readonly(true);
        fs::set_permissions(&f, perm).unwrap();
        remove_file_force(&f).unwrap();
        assert!(!f.exists());
    }
}
