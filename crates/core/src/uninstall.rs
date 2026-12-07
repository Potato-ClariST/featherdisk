//! Running a program's own uninstaller, then finding and removing what it
//! left behind (folders, shortcuts, services, processes, registry keys).
//! "Force remove" skips the uninstaller and goes straight to the leftovers.

use crate::programs::{Program, Source};
use crate::reg::{Hive, RegPath, View};
use crate::win::wide;
use crate::{delete, procs, safety, Progress};
use std::collections::HashSet;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
use windows_sys::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const WAIT_TIMEOUT: u32 = 258;

/// Split a command line into (exe, arguments).
pub fn split_command(cmd: &str) -> Option<(String, String)> {
    let cmd = cmd.trim();
    if cmd.is_empty() {
        return None;
    }
    if let Some(rest) = cmd.strip_prefix('"') {
        let end = rest.find('"')?;
        return Some((rest[..end].to_string(), rest[end + 1..].trim().to_string()));
    }
    let lower = cmd.to_ascii_lowercase();
    let mut pos = 0;
    while let Some(rel) = lower[pos..].find(".exe") {
        let end = pos + rel + 4;
        let next = cmd.as_bytes().get(end).copied();
        if next.is_none() || next.is_some_and(|b| b.is_ascii_whitespace() || b == b'"' || b == b',') {
            return Some((cmd[..end].to_string(), cmd[end..].trim().to_string()));
        }
        pos = end;
    }
    match cmd.split_once(char::is_whitespace) {
        Some((a, b)) => Some((a.to_string(), b.trim().to_string())),
        None => Some((cmd.to_string(), String::new())),
    }
}

fn file_name_lower(exe: &str) -> String {
    Path::new(exe).file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default()
}

fn is_inno(exe: &str) -> bool {
    let n = file_name_lower(exe);
    n.len() == 12 && n.starts_with("unins") && n.ends_with(".exe") && n[5..8].chars().all(|c| c.is_ascii_digit())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Plan {
    Run { exe: String, args: String, quiet: bool },
    Store { full_name: String },
    /// No uninstaller registered: only force removal is possible.
    None,
}

/// How to uninstall `p`. With `prefer_quiet`, use silent switches when the
/// uninstaller is known to support them.
pub fn plan(p: &Program, prefer_quiet: bool) -> Plan {
    if let Source::Store { full_name, .. } = &p.source {
        return Plan::Store { full_name: full_name.clone() };
    }
    if let Some(code) = &p.msi_code {
        let args = if prefer_quiet { format!("/x {code} /qb /norestart") } else { format!("/x {code}") };
        return Plan::Run { exe: "msiexec.exe".into(), args, quiet: prefer_quiet };
    }
    if prefer_quiet {
        if let Some((exe, args)) = p.quiet_uninstall.as_deref().and_then(split_command) {
            return Plan::Run { exe, args, quiet: true };
        }
    }
    let Some((exe, mut args)) = p.uninstall.as_deref().and_then(split_command) else { return Plan::None };
    if file_name_lower(&exe).starts_with("msiexec") {
        // Some entries say /I (repair UI) instead of /X.
        if let Some(rest) = args.strip_prefix("/I").or_else(|| args.strip_prefix("/i")) {
            args = format!("/X{rest}");
        }
        if prefer_quiet {
            args = format!("{args} /qb /norestart").trim().to_string();
        }
        return Plan::Run { exe, args, quiet: prefer_quiet };
    }
    if prefer_quiet && is_inno(&exe) {
        args = format!("{args} /VERYSILENT /SUPPRESSMSGBOXES /NORESTART").trim().to_string();
        return Plan::Run { exe, args, quiet: true };
    }
    Plan::Run { exe, args, quiet: false }
}

#[derive(Clone, Debug, Default)]
pub struct RunOutcome {
    pub exit_code: Option<u32>,
    pub error: Option<String>,
}

/// Uninstallers made with NSIS / Inno Setup copy themselves to %TEMP% and
/// exit immediately; wait for those copies too.
fn helper_running() -> bool {
    procs::list().iter().any(|p| {
        let n = p.name.to_lowercase();
        n == "au_.exe" || n == "un_a.exe" || n == "un_b.exe" || (n.starts_with("_iu") && n.ends_with(".tmp"))
    })
}

fn wait_helpers(prog: &Progress) {
    let start = Instant::now();
    std::thread::sleep(Duration::from_millis(800));
    while helper_running() && !prog.is_cancelled() && start.elapsed() < Duration::from_secs(1800) {
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// Run the program's uninstaller and wait until it (and its helpers) finish.
/// `prog` cancels the wait, not the uninstaller.
pub fn run_uninstaller(plan: &Plan, prog: &Progress) -> RunOutcome {
    match plan {
        Plan::None => RunOutcome { exit_code: None, error: Some("no uninstaller".into()) },
        Plan::Store { full_name } => {
            let script = format!("Remove-AppxPackage -Package '{}'", full_name.replace('\'', "''"));
            match Command::new("powershell.exe")
                .args(["-NoProfile", "-NonInteractive", "-Command", &script])
                .creation_flags(CREATE_NO_WINDOW)
                .output()
            {
                Ok(o) if o.status.success() => RunOutcome { exit_code: Some(0), error: None },
                Ok(o) => RunOutcome {
                    exit_code: o.status.code().map(|c| c as u32),
                    error: Some(String::from_utf8_lossy(&o.stderr).lines().next().unwrap_or("").to_string()),
                },
                Err(e) => RunOutcome { exit_code: None, error: Some(e.to_string()) },
            }
        }
        Plan::Run { exe, args, .. } => {
            // ShellExecuteEx (unlike CreateProcess) shows the UAC prompt for
            // uninstallers that require administrator rights.
            let verb = wide("open");
            let file = wide(exe);
            let params = wide(args);
            let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
            info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
            info.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC;
            info.lpVerb = verb.as_ptr();
            info.lpFile = file.as_ptr();
            info.lpParameters = params.as_ptr();
            info.nShow = SW_SHOWNORMAL;
            if unsafe { ShellExecuteExW(&mut info) } == 0 {
                return RunOutcome { exit_code: None, error: Some(std::io::Error::last_os_error().to_string()) };
            }
            let mut code = None;
            if !info.hProcess.is_null() {
                loop {
                    let r = unsafe { WaitForSingleObject(info.hProcess, 500) };
                    if r != WAIT_TIMEOUT || prog.is_cancelled() {
                        break;
                    }
                }
                let mut c = 0u32;
                if unsafe { GetExitCodeProcess(info.hProcess, &mut c) } != 0 {
                    code = Some(c);
                }
                unsafe { CloseHandle(info.hProcess) };
            }
            wait_helpers(prog);
            RunOutcome { exit_code: code, error: None }
        }
    }
}

// ---------------------------------------------------------------- remnants

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum RemnantKind {
    Folder(PathBuf),
    File(PathBuf),
    Shortcut(PathBuf),
    Registry(RegPath),
    Service(String),
    Process { pid: u32, path: PathBuf },
}

#[derive(Clone, Debug)]
pub struct Remnant {
    pub kind: RemnantKind,
    pub size: u64,
    /// Found by install location / exact name: ticked by default.
    pub sure: bool,
}

impl Remnant {
    pub fn label(&self) -> String {
        match &self.kind {
            RemnantKind::Folder(p) | RemnantKind::File(p) | RemnantKind::Shortcut(p) => p.display().to_string(),
            RemnantKind::Registry(r) => r.display(),
            RemnantKind::Service(s) => s.clone(),
            RemnantKind::Process { pid, path } => format!("{} (PID {pid})", path.display()),
        }
    }
}

/// Lowercase alphanumerics only, with version numbers and bitness removed:
/// "7-Zip 24.08 (x64)" -> "7zip".
pub fn norm_name(s: &str) -> String {
    s.split_whitespace()
        .filter(|w| {
            let w = w.trim_matches(|c: char| c == '(' || c == ')' || c == '[' || c == ']').to_lowercase();
            let versionish = w.chars().any(|c| c.is_ascii_digit())
                && w.chars().all(|c| c.is_ascii_digit() || c == '.' || c == 'v' || c == '-' || c == '_' || c == ',');
            let bitness = ["x64", "x86", "64-bit", "32-bit", "64bit", "32bit", "amd64", "arm64", "win64", "win32"].contains(&w.as_str());
            // "en-US", "zh-TW"
            let b = w.as_bytes();
            let locale = b.len() == 5 && b[2] == b'-' && w.chars().all(|c| c.is_ascii_alphabetic() || c == '-');
            !versionish && !bitness && !locale
        })
        .flat_map(|w| w.chars())
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// "Google LLC" -> "google"
pub fn norm_publisher(s: &str) -> String {
    let stop = ["inc", "llc", "ltd", "co", "corp", "corporation", "gmbh", "limited", "sa", "ag", "bv", "srl", "pty", "plc"];
    s.split(|c: char| c.is_whitespace() || c == ',')
        .map(|w| w.trim_matches('.').to_lowercase())
        .filter(|w| !w.is_empty() && !stop.contains(&w.as_str()))
        .flat_map(|w| w.chars().filter(|c| c.is_alphanumeric()).collect::<Vec<_>>())
        .collect()
}

/// Names never matched on their own: too generic or shared by many programs.
const GENERIC: &[&str] = &[
    "microsoft", "windows", "common", "commonfiles", "update", "updater", "driver", "drivers", "runtime", "tools",
    "app", "apps", "data", "cache", "temp", "program", "programs", "software", "classes", "policies", "clients",
    "wow6432node", "registeredapplications", "intel", "amd", "nvidia", "google", "mozilla", "adobe", "packages",
    "system", "shared", "setup", "installer", "uninstall", "default", "settings", "config", "local", "roaming",
];

struct Names {
    /// Normalised names this program may use for its folders and keys.
    names: Vec<String>,
    publisher: String,
}

fn names_for(p: &Program) -> Names {
    let full = norm_name(&p.name);
    let publisher = norm_publisher(&p.publisher);
    let mut names = vec![full.clone()];
    // "Mozilla Firefox" by Mozilla -> also "firefox".
    if !publisher.is_empty() && full.starts_with(&publisher) && full.len() > publisher.len() + 2 {
        names.push(full[publisher.len()..].to_string());
    }
    names.retain(|n| n.chars().count() >= 3 && !GENERIC.contains(&n.as_str()));
    names.dedup();
    Names { names, publisher }
}

fn env_dir(var: &str) -> Option<PathBuf> {
    std::env::var_os(var).map(PathBuf::from)
}

/// Folders where programs keep files.
pub fn base_dirs() -> Vec<PathBuf> {
    let mut v = Vec::new();
    for var in ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432", "ProgramData", "APPDATA", "LOCALAPPDATA"] {
        v.extend(env_dir(var));
    }
    v.extend(env_dir("LOCALAPPDATA").map(|l| l.join("Programs")));
    let mut seen = HashSet::new();
    v.retain(|p| p.is_dir() && seen.insert(safety::norm(p)));
    v
}

fn shortcut_dirs() -> Vec<PathBuf> {
    let mut v = Vec::new();
    v.extend(env_dir("APPDATA").map(|a| a.join(r"Microsoft\Windows\Start Menu\Programs")));
    v.extend(env_dir("ProgramData").map(|a| a.join(r"Microsoft\Windows\Start Menu\Programs")));
    v.extend(env_dir("USERPROFILE").map(|a| a.join("Desktop")));
    v.extend(env_dir("PUBLIC").map(|a| a.join("Desktop")));
    v.retain(|p| p.is_dir());
    v
}

fn subdirs(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_dir() && !t.is_symlink()))
                .map(|e| e.path())
                .collect()
        })
        .unwrap_or_default()
}

fn dir_name_norm(p: &Path) -> String {
    p.file_name().map(|n| norm_name(&n.to_string_lossy())).unwrap_or_default()
}

/// Folder size and newest modification time (Unix seconds), with optional cancellation.
pub fn folder_stats_cancel(dir: &Path, p: Option<&Progress>) -> (u64, u64) {
    use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_COMPRESSED, FILE_ATTRIBUTE_SPARSE_FILE};
    fn walk(dir_wide: &mut Vec<u16>, acc: &mut (u64, u64), p: Option<&Progress>) {
        if p.is_some_and(|pr| pr.is_cancelled()) {
            return;
        }
        let mut subdirs: Vec<Vec<u16>> = Vec::new();
        let res = crate::walker::visit_dir_wide(dir_wide, |e, dw| {
            acc.1 = acc.1.max(e.modified);
            if e.is_dir {
                if !e.link {
                    subdirs.push(e.name_wide.to_vec());
                }
            } else {
                let disk_size = if e.cloud {
                    0
                } else if e.attrs & (FILE_ATTRIBUTE_SPARSE_FILE | FILE_ATTRIBUTE_COMPRESSED) != 0 {
                    crate::walker::compressed_size_wide(dw, e.name_wide).unwrap_or(e.size)
                } else {
                    e.size
                };
                acc.0 += disk_size;
            }
        });
        if res.is_err() {
            return;
        }
        for sub in subdirs {
            if p.is_some_and(|pr| pr.is_cancelled()) {
                break;
            }
            let orig = dir_wide.len();
            if dir_wide.last() != Some(&(b'\\' as u16)) {
                dir_wide.push(b'\\' as u16);
            }
            dir_wide.extend_from_slice(&sub);
            walk(dir_wide, acc, p);
            dir_wide.truncate(orig);
        }
    }
    let mut acc = (0, 0);
    let mut w = crate::walker::long_path_wide(dir);
    walk(&mut w, &mut acc, p);
    acc
}

/// Folder size and newest modification time (Unix seconds).
pub fn folder_stats(dir: &Path) -> (u64, u64) {
    folder_stats_cancel(dir, None)
}

/// Local path a .lnk file points at (from its LinkInfo block), lowercased.
pub fn lnk_target(path: &Path) -> Option<String> {
    let b = std::fs::read(path).ok()?;
    let u32_at = |o: usize| -> Option<u32> {
        let end = o.checked_add(4)?;
        b.get(o..end).map(|s| u32::from_le_bytes(s.try_into().unwrap()))
    };
    let u16_at = |o: usize| -> Option<u16> {
        let end = o.checked_add(2)?;
        b.get(o..end).map(|s| u16::from_le_bytes(s.try_into().unwrap()))
    };
    if u32_at(0)? != 0x4C {
        return None;
    }
    let flags = u32_at(0x14)?;
    let mut off = 0x4Cusize;
    if flags & 0x1 != 0 {
        let id_len = u16_at(off)? as usize;
        off = off.checked_add(2)?.checked_add(id_len)?;
    }
    if flags & 0x2 == 0 {
        return None;
    }
    let li = off;
    let header = u32_at(li.checked_add(4)?)? as usize;
    if header >= 0x24 {
        let uo = u32_at(li.checked_add(0x1C)?)? as usize;
        if uo > 0 {
            let start = li.checked_add(uo)?;
            let units: Vec<u16> =
                b.get(start..)?.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&c| c != 0).collect();
            return Some(String::from_utf16_lossy(&units).to_lowercase());
        }
    }
    let ao = u32_at(li.checked_add(0x10)?)? as usize;
    let start = li.checked_add(ao)?;
    let s: Vec<u8> = b.get(start..)?.iter().copied().take_while(|&c| c != 0).collect();
    Some(String::from_utf8_lossy(&s).to_lowercase())
}

/// Everything `p` seems to have left behind. `others` are the other installed
/// programs: folders they use are never offered.
pub fn find_remnants(p: &Program, others: &[Program]) -> Vec<Remnant> {
    let n = names_for(p);
    let mut out: Vec<Remnant> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let other_dirs: Vec<String> = others
        .iter()
        .filter(|o| o.id != p.id)
        .filter_map(|o| o.install_location.as_ref())
        .map(|d| safety::norm(d))
        .collect();
    let used_by_other = |dir: &Path| {
        let d = safety::norm(dir);
        other_dirs.iter().any(|o| *o == d || o.starts_with(&format!("{d}\\")))
    };
    let mut add_folder = |dir: PathBuf, sure: bool, out: &mut Vec<Remnant>| {
        if dir.is_dir() && safety::uninstall_allowed(&dir) && !used_by_other(&dir) && seen.insert(safety::norm(&dir)) {
            let (size, _) = folder_stats(&dir);
            out.push(Remnant { kind: RemnantKind::Folder(dir), size, sure });
        }
    };

    // 1. install folder
    if let Some(loc) = &p.install_location {
        add_folder(loc.clone(), !p.location_guessed, &mut out);
    }
    // 2. folders named after the program (or Publisher\Program)
    if !n.names.is_empty() {
        for base in base_dirs() {
            for d in subdirs(&base) {
                let dn = dir_name_norm(&d);
                if n.names.contains(&dn) {
                    add_folder(d, true, &mut out);
                } else if !n.publisher.is_empty() && dn == n.publisher {
                    for g in subdirs(&d) {
                        if n.names.contains(&dir_name_norm(&g)) {
                            add_folder(g, true, &mut out);
                        }
                    }
                }
            }
        }
    }
    if let Source::Store { family, .. } = &p.source {
        if let Some(l) = env_dir("LOCALAPPDATA") {
            add_folder(l.join("Packages").join(family), true, &mut out);
        }
    }

    // 3. shortcuts: named like the program or pointing into its folder
    let install = p.install_location.as_ref().map(|d| format!("{}\\", safety::norm(d)));
    for sd in shortcut_dirs() {
        let mut files: Vec<PathBuf> = Vec::new();
        for entry in std::fs::read_dir(&sd).into_iter().flatten().flatten() {
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_symlink() {
                continue;
            }
            let path = entry.path();
            if ft.is_dir() {
                let dn = dir_name_norm(&path);
                if !n.names.is_empty() && (n.names.contains(&dn) || (!n.publisher.is_empty() && dn == n.publisher && subdirs(&path).is_empty() && others.iter().all(|o| o.id == p.id || norm_publisher(&o.publisher) != n.publisher))) {
                    if seen.insert(safety::norm(&path)) {
                        out.push(Remnant { kind: RemnantKind::Shortcut(path), size: 0, sure: true });
                    }
                } else {
                    files.extend(
                        std::fs::read_dir(&path)
                            .into_iter()
                            .flatten()
                            .flatten()
                            .filter(|e| e.file_type().is_ok_and(|t| !t.is_symlink() && !t.is_dir()))
                            .map(|e| e.path()),
                    );
                }
            } else {
                files.push(path);
            }
        }
        for f in files {
            if !f.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk")) || seen.contains(&safety::norm(&f)) {
                continue;
            }
            let stem = f.file_stem().map(|s| norm_name(&s.to_string_lossy())).unwrap_or_default();
            let by_name = n.names.contains(&stem);
            let by_target = install.as_ref().is_some_and(|i| lnk_target(&f).is_some_and(|t| t.starts_with(i.as_str())));
            if (by_name || by_target) && seen.insert(safety::norm(&f)) {
                out.push(Remnant { kind: RemnantKind::Shortcut(f), size: 0, sure: true });
            }
        }
    }

    // 4. running processes and services from the install folder
    if let Some(i) = &install {
        for pr in procs::list() {
            if let Some(path) = pr.path {
                if format!("{}\\", safety::norm(&path)).starts_with(i.as_str()) {
                    out.push(Remnant { kind: RemnantKind::Process { pid: pr.pid, path }, size: 0, sure: true });
                }
            }
        }
        let services = RegPath::new(Hive::LocalMachine, View::Bit64, r"SYSTEM\CurrentControlSet\Services");
        if let Some(k) = services.open() {
            for name in k.subkeys() {
                let Some(img) = services.child(&name).open().and_then(|s| s.string("ImagePath")) else { continue };
                let img = img.trim_start_matches(r"\??\").trim_matches('"').to_lowercase();
                if img.starts_with(i.as_str()) || img.starts_with(&format!("\"{i}")) {
                    out.push(Remnant { kind: RemnantKind::Service(name), size: 0, sure: true });
                }
            }
        }
    }

    // 5. registry: the Uninstall entry and Software\[Publisher\]Name keys
    if let Source::Desktop { key } = &p.source {
        if key.exists() {
            out.push(Remnant { kind: RemnantKind::Registry(key.clone()), size: 0, sure: true });
        }
    }
    if !n.names.is_empty() {
        let roots = [
            RegPath::new(Hive::CurrentUser, View::Bit64, "Software"),
            RegPath::new(Hive::LocalMachine, View::Bit64, "SOFTWARE"),
            RegPath::new(Hive::LocalMachine, View::Bit32, "SOFTWARE"),
        ];
        let mut seen_keys = HashSet::new();
        for root in roots {
            let Some(k) = root.open() else { continue };
            for sub in k.subkeys() {
                let sn = norm_name(&sub);
                if GENERIC.contains(&sn.as_str()) && !n.publisher.is_empty() && sn != n.publisher {
                    continue;
                }
                if n.names.contains(&sn) {
                    let rp = root.child(&sub);
                    if seen_keys.insert(rp.display().to_lowercase()) {
                        out.push(Remnant { kind: RemnantKind::Registry(rp), size: 0, sure: true });
                    }
                } else if !n.publisher.is_empty() && sn == n.publisher {
                    let pub_key = root.child(&sub);
                    let Some(pk) = pub_key.open() else { continue };
                    for g in pk.subkeys() {
                        if n.names.contains(&norm_name(&g)) {
                            let rp = pub_key.child(&g);
                            if seen_keys.insert(rp.display().to_lowercase()) {
                                out.push(Remnant { kind: RemnantKind::Registry(rp), size: 0, sure: true });
                            }
                        }
                    }
                }
            }
        }
    }
    out
}

#[derive(Debug, Default, Clone)]
pub struct RemovalReport {
    pub removed: usize,
    pub freed: u64,
    pub failed: Vec<(String, String)>,
    /// Folder with .reg backups of deleted registry keys.
    pub backup: Option<PathBuf>,
}

fn sc(args: &[&str]) -> Result<(), String> {
    let out = Command::new("sc.exe").args(args).creation_flags(CREATE_NO_WINDOW).output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stdout).lines().last().unwrap_or("").trim().to_string())
    }
}

/// Remove the selected remnants: end processes, delete services, move files
/// and folders to the Recycle Bin, back up and delete registry keys.
pub fn remove_remnants(items: &[Remnant], p: &Progress) -> RemovalReport {
    let mut rep = RemovalReport::default();
    let mut log = Vec::new();
    p.set_total(items.len() as u64);
    let rank = |r: &Remnant| match r.kind {
        RemnantKind::Process { .. } => 0,
        RemnantKind::Service(_) => 1,
        RemnantKind::File(_) | RemnantKind::Shortcut(_) | RemnantKind::Folder(_) => 2,
        RemnantKind::Registry(_) => 3,
    };
    let mut ordered: Vec<&Remnant> = items.iter().collect();
    ordered.sort_by_key(|r| rank(r));
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let backup_dir = delete::log_dir().join(format!("reg-backup-{secs}"));
    let mut reg_n = 0;
    for r in ordered {
        if p.is_cancelled() {
            break;
        }
        let result: Result<bool, String> = match &r.kind {
            RemnantKind::Process { pid, .. } => {
                if procs::kill(*pid) {
                    std::thread::sleep(Duration::from_millis(300));
                    Ok(true)
                } else {
                    Err("could not end process".into())
                }
            }
            RemnantKind::Service(name) => {
                let _ = sc(&["stop", name]);
                sc(&["delete", name]).map(|()| true)
            }
            RemnantKind::File(path) | RemnantKind::Shortcut(path) | RemnantKind::Folder(path) => {
                let msi_cache = matches!(r.kind, RemnantKind::File(_)) && crate::orphans::is_installer_cache_file(path);
                if !safety::uninstall_allowed(path) && !msi_cache {
                    Err("protected".into())
                } else if std::fs::symlink_metadata(path).is_err() {
                    Ok(false)
                } else {
                    trash::delete(path).map(|()| true).map_err(|e| e.to_string())
                }
            }
            RemnantKind::Registry(key) => {
                if !key.exists() {
                    Ok(false)
                } else {
                    let _ = std::fs::create_dir_all(&backup_dir);
                    reg_n += 1;
                    let file = backup_dir.join(format!("{reg_n:03}.reg"));
                    if key.export(&file) {
                        rep.backup = Some(backup_dir.clone());
                        key.delete().map(|()| true)
                    } else {
                        Err("backup failed, key kept".into())
                    }
                }
            }
        };
        match result {
            Ok(true) => {
                rep.removed += 1;
                rep.freed += r.size;
                log.push(r.label());
            }
            Ok(false) => {}
            Err(e) => rep.failed.push((r.label(), e)),
        }
        p.inc_done(1);
    }
    // Remove publisher folders that are now empty.
    for r in items {
        if let RemnantKind::Folder(path) = &r.kind {
            if let Some(parent) = path.parent() {
                if safety::uninstall_allowed(parent) && std::fs::read_dir(parent).is_ok_and(|mut d| d.next().is_none()) {
                    let _ = std::fs::remove_dir(parent);
                }
            }
        }
    }
    delete::log("uninstall", log.into_iter());
    rep
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_commands() {
        assert_eq!(
            split_command(r#""C:\Program Files\App\uninst.exe" /S"#),
            Some((r"C:\Program Files\App\uninst.exe".into(), "/S".into()))
        );
        assert_eq!(
            split_command(r"C:\Program Files\App\unins000.exe /x"),
            Some((r"C:\Program Files\App\unins000.exe".into(), "/x".into()))
        );
        assert_eq!(
            split_command("MsiExec.exe /I{1234}"),
            Some(("MsiExec.exe".into(), "/I{1234}".into()))
        );
    }

    #[test]
    fn names() {
        assert_eq!(norm_name("7-Zip 24.08 (x64)"), "7zip");
        assert_eq!(norm_name("Mozilla Firefox (x64 en-US)"), "mozillafirefox");
        assert_eq!(norm_name("Notepad++ (64-bit x64)"), "notepad");
        assert_eq!(norm_publisher("Google LLC"), "google");
        assert_eq!(norm_publisher("Igor Pavlov"), "igorpavlov");
        assert!(is_inno(r"C:\x\unins000.exe"));
        assert!(!is_inno(r"C:\x\uninstall.exe"));
    }

    fn program(name: &str, publisher: &str) -> Program {
        Program {
            id: name.into(),
            name: name.into(),
            publisher: publisher.into(),
            version: String::new(),
            install_location: None,
            location_guessed: false,
            install_date: None,
            size: 0,
            uninstall: Some(r#""C:\x\unins000.exe""#.into()),
            quiet_uninstall: None,
            msi_code: None,
            source: Source::Desktop { key: RegPath::new(Hive::CurrentUser, View::Bit64, r"Software\NoSuch") },
            builtin: false,
        }
    }

    #[test]
    fn plans() {
        let p = program("Foo", "Bar");
        assert_eq!(
            plan(&p, true),
            Plan::Run { exe: r"C:\x\unins000.exe".into(), args: "/VERYSILENT /SUPPRESSMSGBOXES /NORESTART".into(), quiet: true }
        );
        let mut m = program("Foo", "Bar");
        m.msi_code = Some("{11111111-2222-3333-4444-555555555555}".into());
        assert!(matches!(plan(&m, false), Plan::Run { ref exe, ref args, .. } if exe == "msiexec.exe" && args.starts_with("/x {")));
        let mut none = program("Foo", "Bar");
        none.uninstall = None;
        assert_eq!(plan(&none, false), Plan::None);
    }

    #[test]
    fn mozilla_firefox_also_matches_firefox() {
        let n = names_for(&program("Mozilla Firefox", "Mozilla"));
        assert!(n.names.contains(&"firefox".to_string()));
        assert_eq!(n.publisher, "mozilla");
    }
}
