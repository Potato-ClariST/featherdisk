//! Guard rails: every delete goes through these checks.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

struct Env {
    windir: String,
    /// Never touched, even by junk rules.
    hard: Vec<String>,
    /// Folders that may hold user files but must never be deleted themselves.
    roots: Vec<String>,
    program_data: String,
    /// Folders in Program Files / ProgramData / AppData shared by many programs.
    shared_uninstall: HashSet<String>,
}

/// Lowercase, backslashes, no `\\?\` prefix, collapsed separators, resolved `.` / `..`, no trailing backslash.
pub fn norm(p: &Path) -> String {
    let raw = p.to_string_lossy();
    let replaced;
    let mut s = if raw.contains('/') {
        replaced = raw.replace('/', "\\");
        replaced.as_str()
    } else {
        raw.as_ref()
    };
    let mut unc = false;
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\").or_else(|| s.strip_prefix(r"\\?\unc\")) {
        s = rest;
        unc = true;
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        s = rest;
    } else if let Some(rest) = s.strip_prefix(r"\\") {
        s = rest;
        unc = true;
    }

    let mut stack: Vec<&str> = Vec::new();
    let mut min_len = 0usize;
    let mut first = true;
    for comp in s.split('\\') {
        if comp.is_empty() || comp == "." {
            continue;
        }
        if comp == ".." {
            if stack.len() > min_len {
                stack.pop();
            } else if !unc && min_len == 0 {
                stack.push("..");
            }
            continue;
        }
        if first {
            first = false;
            if unc {
                // Keep \\server\share anchored once two components exist.
                min_len = 2;
            } else if comp.len() == 2 && comp.as_bytes()[1] == b':' {
                min_len = 1;
            }
        }
        stack.push(comp);
    }

    let mut out = String::with_capacity(s.len() + if unc { 2 } else { 0 });
    if unc {
        out.push_str(r"\\");
    }
    for (i, comp) in stack.iter().enumerate() {
        if i > 0 {
            out.push('\\');
        }
        for c in comp.chars() {
            for lc in c.to_lowercase() {
                out.push(lc);
            }
        }
    }
    out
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

        let mut shared_uninstall = HashSet::new();
        for var in ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432"] {
            if let Some(pf) = env_norm(var) {
                shared_uninstall.insert(pf.clone());
                for d in [
                    "common files", "windowsapps", "microsoft", "windows defender", "windows nt", "internet explorer",
                    "microsoft.net", "dotnet", "reference assemblies", "windows kits", "msbuild", "microsoft sdks",
                    "windows mail", "windows media player", "windows photo viewer", "windows sidebar",
                    "windowspowershell", "modifiablewindowsapps", "uninstall information",
                ] {
                    shared_uninstall.insert(format!("{pf}\\{d}"));
                }
            }
        }
        shared_uninstall.insert(format!("{program_data}\\microsoft"));
        shared_uninstall.insert(format!("{program_data}\\package cache"));
        for var in ["APPDATA", "LOCALAPPDATA"] {
            if let Some(a) = env_norm(var) {
                for d in ["microsoft", "packages", "programs", "temp"] {
                    shared_uninstall.insert(format!("{a}\\{d}"));
                }
            }
        }

        Env { windir, hard, roots, program_data, shared_uninstall }
    })
}

fn inside(path: &str, dir: &str) -> bool {
    path == dir || (path.starts_with(dir) && path.as_bytes().get(dir.len()) == Some(&b'\\'))
}

/// Depth of a normalised path: `c:` = 0, `c:\a` = 1.
fn depth(n: &str) -> usize {
    n.split('\\').filter(|s| !s.is_empty()).count().saturating_sub(1)
}

fn is_hard_protected_norm(n: &str, is_abs: bool) -> bool {
    if depth(n) < 2 || !is_abs {
        return true;
    }
    let e = env();
    e.hard.iter().any(|h| inside(n, h)) || e.roots.iter().any(|r| n == r)
}

/// True for paths that must never be deleted by anything.
pub fn is_hard_protected(path: &Path) -> bool {
    let n = norm(path);
    is_hard_protected_norm(&n, path.is_absolute())
}

/// Junk files may only be deleted strictly inside one of their rule's pre-normalised roots.
pub fn junk_allowed_norm(path: &Path, norm_roots: &[String]) -> bool {
    let n = norm(path);
    !is_hard_protected_norm(&n, path.is_absolute())
        && norm_roots.iter().any(|r| n != *r && inside(&n, r))
}

/// Junk files may only be deleted strictly inside one of their rule's roots.
pub fn junk_allowed(path: &Path, roots: &[PathBuf]) -> bool {
    let n = norm(path);
    !is_hard_protected_norm(&n, path.is_absolute())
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

    #[test]
    fn norm_prevents_traversal_and_normalizes_unc() {
        let root = PathBuf::from(r"C:\Users\x\AppData\Local\Temp");
        assert!(!junk_allowed(
            Path::new(r"C:\Users\x\AppData\Local\Temp\..\..\..\..\..\Windows\System32\cmd.exe"),
            &[root.clone()]
        ));
        assert!(is_hard_protected(Path::new(r"C:\Users\x\..\..\Windows\System32\cmd.exe")));
        assert_eq!(norm(Path::new(r"C:\Users\x\..\Windows")), r"c:\users\windows");
        assert_eq!(norm(Path::new(r"C:\a\\b/./c\..\d\")), r"c:\a\b\d");
        assert_eq!(norm(Path::new(r"\\?\UNC\Server\Share\Folder\..\File.txt")), r"\\server\share\file.txt");
        assert_eq!(norm(Path::new(r"C:\..\..\Windows")), r"c:\windows");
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
    !e.shared_uninstall.contains(&n)
}

/// Windows / Program Files and friends (pre-normalised): skipped when hunting duplicates.
pub fn is_system_dir_norm(n: &str) -> bool {
    let e = env();
    if inside(n, &e.windir) || e.hard.iter().any(|h| inside(n, h)) {
        return true;
    }
    let name = n.rsplit('\\').next().unwrap_or("");
    name == "$recycle.bin" || name == "system volume information"
}

/// Windows / Program Files and friends: skipped when hunting duplicates.
pub fn is_system_dir(path: &Path) -> bool {
    is_system_dir_norm(&norm(path))
}
