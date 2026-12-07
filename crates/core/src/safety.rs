//! Guard rails: every delete goes through these checks.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

struct Env {
    windir: String,
    /// Never touched, even by junk rules.
    hard: Vec<String>,
    /// Folders that may hold user files but must never be deleted themselves.
    roots: Vec<String>,
    program_data: String,
}

/// Lowercase, backslashes, no `\\?\` prefix, no trailing backslash.
pub fn norm(p: &Path) -> String {
    let s = p.to_string_lossy().replace('/', "\\");
    let s = s.strip_prefix(r"\\?\").unwrap_or(&s);
    s.trim_end_matches('\\').to_lowercase()
}

fn env_norm(var: &str) -> Option<String> {
    std::env::var_os(var).map(|v| norm(Path::new(&v)))
}

fn env() -> &'static Env {
    static ENV: OnceLock<Env> = OnceLock::new();
    ENV.get_or_init(|| {
        let windir = env_norm("SystemRoot").unwrap_or_else(|| r"c:\windows".into());
        let mut hard: Vec<String> = [
            "system32", "syswow64", "winsxs", "servicing", "boot", "fonts", "installer",
            "systemapps", "assembly", "microsoft.net", "systemresources", "inf", "immersivecontrolpanel",
        ]
        .iter()
        .map(|d| format!("{windir}\\{d}"))
        .collect();
        for var in ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432"] {
            hard.extend(env_norm(var));
        }
        let mut roots: Vec<String> = Vec::new();
        roots.extend(env_norm("USERPROFILE"));
        roots.extend(env_norm("PUBLIC"));
        roots.extend(env_norm("APPDATA"));
        roots.extend(env_norm("LOCALAPPDATA"));
        if let Some(profile) = env_norm("USERPROFILE") {
            for d in ["desktop", "documents", "downloads", "pictures", "music", "videos", "onedrive"] {
                roots.push(format!("{profile}\\{d}"));
            }
            if let Some(parent) = Path::new(&profile).parent() {
                roots.push(norm(parent));
            }
        }
        let program_data = env_norm("ProgramData").unwrap_or_else(|| r"c:\programdata".into());
        Env { windir, hard, roots, program_data }
    })
}

fn inside(path: &str, dir: &str) -> bool {
    path == dir || (path.starts_with(dir) && path.as_bytes().get(dir.len()) == Some(&b'\\'))
}

/// Depth of a normalised path: `c:` = 0, `c:\a` = 1.
fn depth(n: &str) -> usize {
    n.split('\\').filter(|s| !s.is_empty()).count().saturating_sub(1)
}

/// True for paths that must never be deleted by anything.
pub fn is_hard_protected(path: &Path) -> bool {
    let n = norm(path);
    if depth(&n) < 2 || !path.is_absolute() {
        return true;
    }
    let e = env();
    e.hard.iter().any(|h| inside(&n, h)) || e.roots.iter().any(|r| &n == r)
}

/// Junk files may only be deleted strictly inside one of their rule's roots.
pub fn junk_allowed(path: &Path, roots: &[PathBuf]) -> bool {
    let n = norm(path);
    !is_hard_protected(path)
        && roots.iter().any(|r| {
            let r = norm(r);
            n != r && inside(&n, &r)
        })
}

/// Check for files the user picked (large files, duplicates).
pub fn user_delete_allowed(path: &Path) -> Result<(), &'static str> {
    if is_hard_protected(path) {
        return Err("protected");
    }
    let n = norm(path);
    let e = env();
    if inside(&n, &e.windir) {
        return Err("windows folder");
    }
    if n == e.program_data || depth(&n) < 2 {
        return Err("protected");
    }
    let name = n.rsplit('\\').next().unwrap_or("");
    if ["pagefile.sys", "hiberfil.sys", "swapfile.sys", "dumpstack.log.tmp"].contains(&name) {
        return Err("system file");
    }
    if n.contains("\\system volume information") || n.contains("\\$recycle.bin") {
        return Err("system folder");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protects_system_dirs() {
        let windir = std::env::var("SystemRoot").unwrap();
        assert!(is_hard_protected(Path::new(&format!(r"{windir}\System32\kernel32.dll"))));
        assert!(is_hard_protected(Path::new(r"C:\")));
        assert!(is_hard_protected(Path::new(r"C:\Users")));
        let profile = std::env::var("USERPROFILE").unwrap();
        assert!(is_hard_protected(Path::new(&profile)));
        assert!(is_hard_protected(Path::new(&format!(r"{profile}\Documents"))));
        assert!(!is_hard_protected(Path::new(&format!(r"{profile}\Documents\a.txt"))));
    }

    #[test]
    fn junk_must_be_inside_root() {
        let root = PathBuf::from(r"C:\Users\x\AppData\Local\Temp");
        assert!(junk_allowed(Path::new(r"C:\Users\x\AppData\Local\Temp\a\b.tmp"), &[root.clone()]));
        assert!(!junk_allowed(&root, &[root.clone()]));
        assert!(!junk_allowed(Path::new(r"C:\Users\x\AppData\Local\Temp2\b"), &[root.clone()]));
        assert!(!junk_allowed(Path::new(r"C:\Users\x\Documents\b"), &[root]));
    }

    #[test]
    fn user_delete_rules() {
        let windir = std::env::var("SystemRoot").unwrap();
        assert!(user_delete_allowed(Path::new(&format!(r"{windir}\Temp\x.log"))).is_err());
        assert!(user_delete_allowed(Path::new(r"C:\pagefile.sys")).is_err());
        assert!(user_delete_allowed(Path::new(r"D:\Movies\big.mkv")).is_ok());
    }
}

/// Leftovers of a removed program may be deleted inside Program Files,
/// ProgramData and AppData, but never those roots themselves, folders shared
/// by many programs, anything in Windows, or a drive root.
pub fn uninstall_allowed(path: &Path) -> bool {
    let n = norm(path);
    if depth(&n) < 1 || !path.is_absolute() {
        return false;
    }
    let e = env();
    if inside(&n, &e.windir) || e.roots.iter().any(|r| *r == n) || n == e.program_data {
        return false;
    }
    let mut shared: Vec<String> = Vec::new();
    for var in ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432"] {
        if let Some(pf) = env_norm(var) {
            if n == pf {
                return false;
            }
            for d in [
                "common files", "windowsapps", "microsoft", "windows defender", "windows nt", "internet explorer",
                "microsoft.net", "dotnet", "reference assemblies", "windows kits", "msbuild", "microsoft sdks",
                "windows mail", "windows media player", "windows photo viewer", "windows sidebar",
                "windowspowershell", "modifiablewindowsapps", "uninstall information",
            ] {
                shared.push(format!("{pf}\\{d}"));
            }
        }
    }
    shared.push(format!("{}\\microsoft", e.program_data));
    shared.push(format!("{}\\package cache", e.program_data));
    for var in ["APPDATA", "LOCALAPPDATA"] {
        if let Some(a) = env_norm(var) {
            for d in ["microsoft", "packages", "programs", "temp"] {
                shared.push(format!("{a}\\{d}"));
            }
        }
    }
    !shared.contains(&n)
}

/// Windows / Program Files and friends: skipped when hunting duplicates.
pub fn is_system_dir(path: &Path) -> bool {
    let n = norm(path);
    let e = env();
    if inside(&n, &e.windir) || e.hard.iter().any(|h| inside(&n, h)) {
        return true;
    }
    let name = n.rsplit('\\').next().unwrap_or("");
    name == "$recycle.bin" || name == "system volume information"
}
