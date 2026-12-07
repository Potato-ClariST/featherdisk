//! Leftovers of programs that are already gone:
//! - folders in Program Files / ProgramData / AppData that no installed
//!   program, running process or known Windows component accounts for;
//! - Windows Installer cache files (C:\Windows\Installer\*.msi / *.msp) that
//!   no installed product or patch references (admin only).

use crate::programs::{Program, Source};
use crate::uninstall::{base_dirs, folder_stats_cancel, norm_name, norm_publisher};
use crate::win::wide;
use crate::{procs, safety, Progress};
use rayon::prelude::*;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use windows_sys::Win32::System::ApplicationInstallationAndServicing::{
    MsiEnumPatchesExW, MsiEnumProductsExW, MsiGetPatchInfoExW, MsiGetProductInfoExW,
};

/// Folders touched in the last N days are assumed to be in use.
pub const MIN_IDLE_DAYS: u64 = 30;

#[derive(Clone, Debug)]
pub struct Orphan {
    pub path: PathBuf,
    pub size: u64,
    /// Newest change inside the folder (Unix seconds).
    pub modified: u64,
}

/// Folder names that belong to Windows, drivers or shared runtimes.
const KNOWN: &[&str] = &[
    "microsoft", "windows", "commonfiles", "packages", "temp", "microsoftnet", "dotnet", "internetexplorer",
    "modifiablewindowsapps", "windowsapps", "uninstallinformation", "referenceassemblies", "msbuild", "windowskits",
    "packagecache", "comms", "connecteddevicesplatform", "crashdumps", "d3dscache", "programs", "publishers",
    "peerdistrepub", "ssh", "usoprivate", "usoshared", "softwaredistribution", "applicationdata", "desktop",
    "documents", "startmenu", "templates", "favorites", "grouppolicy", "regid19910843com", "intel", "nvidia",
    "nvidiacorporation", "amd", "ati", "realtek", "windowsdefender", "windowsdefenderadvancedthreatprotection",
    "windowsmail", "windowsmediaplayer", "windowsnt", "windowsphotoviewer", "windowssidebar", "windowspowershell",
    "microsoftsdks", "microsoftanalysisservices", "iisexpress", "microsoftsqlserver", "microsoftvisualstudio",
    "microsoftoffice", "microsoftupdatehealthtools", "msecache", "installshieldinstallationinformation",
    "regid", "nuget", "npmcache", "pip", "pypa", "virtualstore", "history", "inetcache", "cookies", "fonts",
    "identities", "mozilla", "google", "adobe", "apple", "applecomputer", "oracle", "java", "vmware",
    "squirreltemp", "electron", "crashpad", "diagnostics", "logs", "cache", "updater", "tools", "backup",
    "programdata", "default", "public", "all users", "allusers", "lowlevel", "assembly",
];

/// Created by developer runtimes (Node, Python, cloud CLIs) that are installed
/// under other names.
const DEV_TOOLS: &[&str] = &[
    "npm", "npmcache", "yarn", "pnpm", "nodegyp", "matplotlib", "pylint", "jupyter", "ipython", "pypoetry", "conda",
    "gcloud", "azure", "aws", "msplaywright", "msplaywrightgo", "playwright", "puppeteer", "cypress", "electronbuilder",
    "placeholdertilelogofolder", "jetbrains", "github", "githubdesktop", "code", "vscode",
];

struct Matcher {
    tokens: Vec<String>,
    /// Exact matches only (acronyms like "wsl").
    acronyms: Vec<String>,
    install_dirs: Vec<String>,
}

/// "Windows Subsystem for Linux" -> "wsl"
fn acronym(name: &str) -> String {
    let stop = ["for", "of", "and", "the", "to", "a"];
    name.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty() && !stop.contains(&w.to_lowercase().as_str()))
        .filter_map(|w| w.chars().next())
        .filter(|c| c.is_alphabetic())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Folder names a program's files live under: its install folder and the
/// folders of its uninstaller / icon, plus their parents ("FTNN\bin").
fn path_tokens(p: &Program) -> Vec<String> {
    let mut v = Vec::new();
    let mut dirs: Vec<PathBuf> = p.install_location.iter().cloned().collect();
    for cmd in [p.uninstall.as_deref(), p.quiet_uninstall.as_deref()].into_iter().flatten() {
        if let Some(exe) = crate::programs::command_exe(cmd) {
            dirs.extend(exe.parent().map(Path::to_path_buf));
        }
    }
    for d in dirs {
        for c in d.components().rev().take(3) {
            let s = norm_name(&c.as_os_str().to_string_lossy());
            if s.chars().count() >= 3 && !KNOWN.contains(&s.as_str()) {
                v.push(s);
            }
        }
    }
    v
}

impl Matcher {
    fn new(programs: &[Program]) -> Self {
        let mut tokens = Vec::new();
        let mut acronyms = Vec::new();
        let mut install_dirs = Vec::new();
        for p in programs {
            tokens.push(norm_name(&p.name));
            tokens.push(norm_publisher(&p.publisher));
            // Every distinctive word: "Riot Client" -> "riot".
            for w in p.name.split(|c: char| !c.is_alphanumeric()).chain(p.publisher.split(|c: char| !c.is_alphanumeric())) {
                let w = norm_name(w);
                if w.chars().count() >= 4 && !KNOWN.contains(&w.as_str()) && !w.chars().all(|c| c.is_ascii_digit()) {
                    tokens.push(w);
                }
            }
            tokens.extend(path_tokens(p));
            let a = acronym(&p.name);
            if a.chars().count() >= 3 {
                acronyms.push(a);
            }
            if let Source::Store { family, .. } = &p.source {
                tokens.push(norm_name(family.split('_').next().unwrap_or(family)));
            }
            if let Some(d) = &p.install_location {
                install_dirs.push(safety::norm(d));
            }
        }
        for pr in procs::list() {
            if let Some(path) = pr.path {
                if let Some(parent) = path.parent() {
                    install_dirs.push(safety::norm(parent));
                }
            }
        }
        tokens.retain(|t| t.chars().count() >= 3);
        tokens.sort();
        tokens.dedup();
        Matcher { tokens, acronyms, install_dirs }
    }

    /// True when some installed program or running process explains `dir`.
    fn explains(&self, dir: &Path) -> bool {
        let d = safety::norm(dir);
        let related = |a: &str, b: &str| {
            a == b
                || (a.starts_with(b) && a.as_bytes().get(b.len()) == Some(&b'\\'))
                || (b.starts_with(a) && b.as_bytes().get(a.len()) == Some(&b'\\'))
        };
        if self.install_dirs.iter().any(|i| related(i, &d)) {
            return true;
        }
        let name = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let n = norm_name(&name);
        if n.chars().count() < 3
            || KNOWN.contains(&n.as_str())
            || DEV_TOOLS.iter().any(|d| n == *d || n.starts_with(d))
            || name.starts_with('.')
            || name.starts_with('{')
            || self.acronyms.contains(&n)
        {
            return true;
        }
        let long = n.chars().count() >= 4;
        self.tokens.iter().any(|t| {
            *t == n || n.starts_with(t.as_str()) || (long && t.contains(&n)) || (t.chars().count() >= 4 && n.contains(t.as_str()))
        })
    }
}

/// Folders left by programs that are no longer installed.
pub fn scan_folders(programs: &[Program], p: &Progress) -> Vec<Orphan> {
    let m = Matcher::new(programs);
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let cutoff = now.saturating_sub(MIN_IDLE_DAYS * 86_400);
    let mut candidates: Vec<PathBuf> = Vec::new();
    for base in base_dirs() {
        for entry in std::fs::read_dir(&base).into_iter().flatten().flatten() {
            if !entry.file_type().is_ok_and(|t| t.is_dir() && !t.is_symlink()) {
                continue;
            }
            let path = entry.path();
            if safety::uninstall_allowed(&path) && !m.explains(&path) {
                candidates.push(path);
            }
        }
    }
    p.set_total(candidates.len() as u64);
    let mut out: Vec<Orphan> = crate::walker::io_pool().install(|| {
        candidates
            .into_par_iter()
            .filter_map(|path| {
                if p.is_cancelled() {
                    return None;
                }
                p.set_message(path.display().to_string());
                let (size, modified) = folder_stats_cancel(&path, Some(p));
                p.inc_done(1);
                (!p.is_cancelled() && modified <= cutoff && size > 0).then_some(Orphan { path, size, modified })
            })
            .collect()
    });
    out.sort_by(|a, b| b.size.cmp(&a.size));
    out
}

// ------------------------------------------------------- Windows Installer

const ERROR_SUCCESS: u32 = 0;
const ERROR_NO_MORE_ITEMS: u32 = 259;
const ERROR_MORE_DATA: u32 = 234;
const ALL_USERS: &str = "s-1-1-0";
const CONTEXT_ALL: i32 = 7;
const CONTEXT_MACHINE: i32 = 4;
const PATCH_STATE_ALL: u32 = 15;

fn from_buf(buf: &[u16]) -> String {
    crate::win::from_wide(buf)
}

/// Read a product / patch property, growing the buffer when needed.
fn read_prop(f: impl Fn(*mut u16, *mut u32) -> u32) -> Option<String> {
    let mut len = 512u32;
    loop {
        let mut buf = vec![0u16; len as usize + 1];
        let mut l = len + 1;
        match f(buf.as_mut_ptr(), &mut l) {
            ERROR_SUCCESS => return Some(from_buf(&buf)),
            ERROR_MORE_DATA => {
                let next = l.max(len.saturating_mul(2));
                if next > 65536 {
                    return None;
                }
                len = next;
            }
            _ => return None,
        }
    }
}

/// Every LocalPackage path referenced by installed products and patches.
/// None when enumeration failed (then nothing may be called an orphan).
fn referenced_packages() -> Option<HashSet<String>> {
    let mut set = HashSet::new();
    let all = wide(ALL_USERS);
    let local_package = wide("LocalPackage");
    let mut products = 0;
    for i in 0.. {
        let mut code = [0u16; 39];
        let mut ctx: i32 = 0;
        let mut sid = [0u16; 256];
        let mut sid_len = sid.len() as u32;
        let r = unsafe {
            MsiEnumProductsExW(
                std::ptr::null(),
                all.as_ptr(),
                CONTEXT_ALL as _,
                i,
                code.as_mut_ptr(),
                &mut ctx as *mut i32 as *mut _,
                sid.as_mut_ptr(),
                &mut sid_len,
            )
        };
        if r == ERROR_NO_MORE_ITEMS {
            break;
        }
        if r != ERROR_SUCCESS {
            return None;
        }
        products += 1;
        let sid_ptr = if ctx == CONTEXT_MACHINE || sid_len == 0 { std::ptr::null() } else { sid.as_ptr() };
        if let Some(pkg) = read_prop(|b, l| unsafe {
            MsiGetProductInfoExW(code.as_ptr(), sid_ptr, ctx as _, local_package.as_ptr(), b, l)
        }) {
            set.insert(safety::norm(Path::new(&pkg)));
        }
    }
    for i in 0.. {
        let mut patch = [0u16; 39];
        let mut product = [0u16; 39];
        let mut ctx: i32 = 0;
        let mut sid = [0u16; 256];
        let mut sid_len = sid.len() as u32;
        let r = unsafe {
            MsiEnumPatchesExW(
                std::ptr::null(),
                all.as_ptr(),
                CONTEXT_ALL as _,
                PATCH_STATE_ALL as _,
                i,
                patch.as_mut_ptr(),
                product.as_mut_ptr(),
                &mut ctx as *mut i32 as *mut _,
                sid.as_mut_ptr(),
                &mut sid_len,
            )
        };
        if r == ERROR_NO_MORE_ITEMS {
            break;
        }
        if r != ERROR_SUCCESS {
            return None;
        }
        let sid_ptr = if ctx == CONTEXT_MACHINE || sid_len == 0 { std::ptr::null() } else { sid.as_ptr() };
        if let Some(pkg) = read_prop(|b, l| unsafe {
            MsiGetPatchInfoExW(patch.as_ptr(), product.as_ptr(), sid_ptr, ctx as _, local_package.as_ptr(), b, l)
        }) {
            set.insert(safety::norm(Path::new(&pkg)));
        }
    }
    (products > 0).then_some(set)
}

pub fn installer_dir() -> PathBuf {
    std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows")).join("Installer")
}

/// Unreferenced *.msi / *.msp files directly in C:\Windows\Installer.
/// Needs administrator rights; returns nothing when anything looks off.
pub fn scan_installer_cache() -> Vec<Orphan> {
    let Some(refs) = referenced_packages() else { return Vec::new() };
    let mut out = Vec::new();
    for e in std::fs::read_dir(installer_dir()).into_iter().flatten().flatten() {
        let path = e.path();
        let ext = path.extension().map(|x| x.to_string_lossy().to_lowercase()).unwrap_or_default();
        if (ext == "msi" || ext == "msp") && !refs.contains(&safety::norm(&path)) {
            if let Ok(meta) = e.metadata() {
                if meta.is_file() {
                    let modified = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
                    out.push(Orphan { path, size: meta.len(), modified });
                }
            }
        }
    }
    out.sort_by(|a, b| b.size.cmp(&a.size));
    out
}

/// Only files directly inside C:\Windows\Installer with .msi / .msp may be removed.
pub fn is_installer_cache_file(path: &Path) -> bool {
    let ext = path.extension().map(|x| x.to_string_lossy().to_lowercase()).unwrap_or_default();
    path.parent().is_some_and(|p| safety::norm(p) == safety::norm(&installer_dir())) && (ext == "msi" || ext == "msp")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installer_cache_guard() {
        assert!(is_installer_cache_file(&installer_dir().join("1a2b3c.msi")));
        assert!(!is_installer_cache_file(&installer_dir().join("sub").join("x.msi")));
        assert!(!is_installer_cache_file(&installer_dir().join("x.exe")));
    }

    #[test]
    fn matcher_explains_installed_and_known() {
        let p = Program {
            id: "x".into(),
            name: "Foo Studio 3".into(),
            publisher: "Bar Software Inc.".into(),
            version: String::new(),
            install_location: None,
            location_guessed: false,
            install_date: None,
            size: 0,
            uninstall: None,
            quiet_uninstall: None,
            msi_code: None,
            source: Source::Desktop { key: crate::reg::RegPath::new(crate::reg::Hive::CurrentUser, crate::reg::View::Bit64, "x") },
            builtin: false,
        };
        let m = Matcher::new(&[p]);
        assert!(m.explains(Path::new(r"C:\Program Files\Foo Studio")));
        assert!(m.explains(Path::new(r"C:\ProgramData\Bar Software")));
        assert!(m.explains(Path::new(r"C:\ProgramData\Microsoft")));
        assert!(!m.explains(Path::new(r"C:\ProgramData\Long Gone Tool")));
    }
}
