//! Installed programs: desktop programs from the Uninstall registry keys and
//! Store (AppX / MSIX) apps from PowerShell.

use crate::reg::{Hive, RegPath, View};
use std::collections::HashSet;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

const UNINSTALL: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    /// Entry under an Uninstall key.
    Desktop { key: RegPath },
    /// Store / MSIX package.
    Store { full_name: String, family: String },
}

#[derive(Clone, Debug)]
pub struct Program {
    pub id: String,
    pub name: String,
    pub publisher: String,
    pub version: String,
    pub install_location: Option<PathBuf>,
    /// Location came from the uninstaller / icon path, not InstallLocation.
    pub location_guessed: bool,
    /// "YYYY-MM-DD"
    pub install_date: Option<String>,
    pub size: u64,
    pub uninstall: Option<String>,
    pub quiet_uninstall: Option<String>,
    /// Windows Installer product code `{GUID}`.
    pub msi_code: Option<String>,
    pub source: Source,
    /// Preinstalled Microsoft Store app.
    pub builtin: bool,
}

impl Program {
    pub fn is_store(&self) -> bool {
        matches!(self.source, Source::Store { .. })
    }
}

fn clean_path(s: &str) -> Option<PathBuf> {
    let s = s.trim().trim_matches('"').trim();
    let s = s.split(',').next().unwrap_or(s).trim().trim_matches('"');
    let s = s.trim_end_matches('\\');
    (s.len() > 3 && Path::new(s).is_absolute()).then(|| PathBuf::from(s))
}

/// Executable part of a command line.
pub fn command_exe(cmd: &str) -> Option<PathBuf> {
    crate::uninstall::split_command(cmd).map(|(exe, _)| PathBuf::from(exe))
}

/// A folder that is the program's own (not Windows, an installer cache or a temp folder).
fn plausible_install_dir(dir: &Path) -> bool {
    let n = crate::safety::norm(dir);
    !crate::safety::is_system_dir(dir)
        && !n.contains("\\package cache\\")
        && !n.contains("\\installshield installation information")
        && !n.contains("\\temp\\")
        && !n.ends_with("\\temp")
        && dir.is_dir()
}

fn is_guid(s: &str) -> bool {
    s.len() == 38 && s.starts_with('{') && s.ends_with('}')
}

fn read_entry(key: &RegPath) -> Option<Program> {
    let k = key.open()?;
    let name = k.string("DisplayName")?;
    if k.dword("SystemComponent") == Some(1) || k.string("ParentKeyName").is_some() {
        return None;
    }
    if let Some(rt) = k.string("ReleaseType") {
        if ["update", "hotfix", "security update", "update rollup", "servicepack"].contains(&rt.to_lowercase().as_str()) {
            return None;
        }
    }
    let uninstall = k.string("UninstallString");
    let key_name = key.path.rsplit('\\').next().unwrap_or("").to_string();
    let msi_code = (k.dword("WindowsInstaller") == Some(1) && is_guid(&key_name)).then(|| key_name.clone());
    let mut location_guessed = false;
    let install_location = k
        .string("InstallLocation")
        .and_then(|s| clean_path(&s))
        .filter(|p| p.is_dir())
        .or_else(|| {
            location_guessed = true;
            let from_uninst = uninstall
                .as_deref()
                .and_then(command_exe)
                .and_then(|e| e.parent().map(Path::to_path_buf))
                .filter(|d| plausible_install_dir(d));
            from_uninst.or_else(|| {
                k.string("DisplayIcon")
                    .and_then(|s| clean_path(&s))
                    .and_then(|e| e.parent().map(Path::to_path_buf))
                    .filter(|d| plausible_install_dir(d))
            })
        });
    let install_date = k.string("InstallDate").filter(|d| d.len() == 8 && d.chars().all(|c| c.is_ascii_digit())).map(|d| {
        format!("{}-{}-{}", &d[0..4], &d[4..6], &d[6..8])
    });
    Some(Program {
        id: format!("{}|{:?}|{}", key.reg_exe_name(), key.view, key_name),
        name,
        publisher: k.string("Publisher").unwrap_or_default(),
        version: k.string("DisplayVersion").unwrap_or_default(),
        install_location,
        location_guessed,
        install_date,
        size: k.dword("EstimatedSize").map_or(0, |kb| kb as u64 * 1024),
        uninstall,
        quiet_uninstall: k.string("QuietUninstallString"),
        msi_code,
        source: Source::Desktop { key: key.clone() },
        builtin: false,
    })
}

pub fn list_desktop() -> Vec<Program> {
    let roots = [
        RegPath::new(Hive::LocalMachine, View::Bit64, UNINSTALL),
        RegPath::new(Hive::LocalMachine, View::Bit32, UNINSTALL),
        RegPath::new(Hive::CurrentUser, View::Bit64, UNINSTALL),
    ];
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for root in roots {
        let Some(k) = root.open() else { continue };
        for sub in k.subkeys() {
            if let Some(p) = read_entry(&root.child(&sub)) {
                // The same product can appear in several views.
                if seen.insert((p.name.to_lowercase(), p.version.clone(), p.msi_code.clone())) {
                    out.push(p);
                }
            }
        }
    }
    out
}

/// Fallback when the manifest has no readable name:
/// "Microsoft.XboxGamingOverlay" -> "Xbox Gaming Overlay",
/// "CanonicalGroupLimited.Ubuntu22.04LTS" -> "Ubuntu22 04LTS".
pub fn pretty_package_name(name: &str) -> String {
    let rest = match name.split_once('.') {
        Some((_, r)) if !r.is_empty() => r,
        _ => name,
    };
    let last = rest.replace('.', " ");
    let mut out = String::new();
    let chars: Vec<char> = last.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        let prev = if i > 0 { chars[i - 1] } else { ' ' };
        if prev != ' ' && c.is_uppercase() && (prev.is_lowercase() || chars.get(i + 1).is_some_and(|n| n.is_lowercase()) && prev.is_uppercase()) {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

fn xml_tag<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    let tb = tag.as_bytes();
    let xb = xml.as_bytes();
    let mut pos = 0;
    while let Some(rel) = xml[pos..].find(tag) {
        let s = pos + rel;
        let e = s + tb.len();
        if s > 0 && xb[s - 1] == b'<' && xb.get(e) == Some(&b'>') {
            let content_start = e + 1;
            let mut cpos = content_start;
            while let Some(crel) = xml[cpos..].find(tag) {
                let cs = cpos + crel;
                let ce = cs + tb.len();
                if cs >= 2 && xb[cs - 2] == b'<' && xb[cs - 1] == b'/' && xb.get(ce) == Some(&b'>') {
                    return Some(xml[content_start..cs - 2].trim());
                }
                cpos = ce;
            }
            return None;
        }
        pos = e;
    }
    None
}

struct Manifest {
    name: Option<String>,
    publisher: Option<String>,
    framework: bool,
}

/// Display name, publisher name and framework flag from AppxManifest.xml.
fn manifest_info(install: &Path) -> Manifest {
    let Ok(xml) = std::fs::read_to_string(install.join("AppxManifest.xml")) else {
        return Manifest { name: None, publisher: None, framework: false };
    };
    let props = xml.find("<Properties>").map(|i| &xml[i..]).unwrap_or(&xml);
    let readable = |tag: &str| {
        xml_tag(props, tag).filter(|n| !n.is_empty() && !n.starts_with("ms-resource:")).map(|n| n.replace("&amp;", "&"))
    };
    Manifest {
        name: readable("DisplayName"),
        publisher: readable("PublisherDisplayName"),
        framework: xml_tag(props, "Framework").is_some_and(|v| v.eq_ignore_ascii_case("true")),
    }
}

fn json_str(v: &serde_json::Value, k: &str) -> String {
    match &v[k] {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// Store apps for the current user (frameworks and non-removable system apps excluded).
pub fn list_store() -> Vec<Program> {
    let script = "[Console]::OutputEncoding=[Text.Encoding]::UTF8; \
        Get-AppxPackage -PackageTypeFilter Main | \
        Select-Object Name,PackageFullName,PackageFamilyName,Publisher,Version,InstallLocation,\
        @{n='Sig';e={[string]$_.SignatureKind}},NonRemovable,IsFramework | ConvertTo-Json -Compress";
    let Ok(out) = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let Ok(v) = serde_json::from_str::<serde_json::Value>(text.trim()) else { return Vec::new() };
    let items = match v {
        serde_json::Value::Array(a) => a,
        other => vec![other],
    };
    use rayon::prelude::*;
    crate::walker::cpu_pool().install(|| {
        items
            .par_iter()
            .filter(|p| p["NonRemovable"] != true && p["IsFramework"] != true && json_str(p, "Sig") != "System")
            .filter_map(|p| {
                let full = json_str(p, "PackageFullName");
                let publisher_dn = json_str(p, "Publisher");
                let publisher = publisher_dn
                    .split(',')
                    .find_map(|part| part.trim().strip_prefix("CN="))
                    .unwrap_or(&publisher_dn)
                    .trim_matches('"')
                    .to_string();
                // "Microsoft Windows" signs parts of the OS itself.
                if publisher == "Microsoft Windows" {
                    return None;
                }
                let install = PathBuf::from(json_str(p, "InstallLocation"));
                let m = manifest_info(&install);
                if m.framework {
                    return None;
                }
                Some(Program {
                    id: format!("appx|{full}"),
                    name: m.name.unwrap_or_else(|| pretty_package_name(&json_str(p, "Name"))),
                    builtin: publisher.starts_with("Microsoft Corporation"),
                    publisher: m.publisher.unwrap_or(publisher),
                    version: json_str(p, "Version"),
                    install_location: Some(install).filter(|p| !p.as_os_str().is_empty()),
                    location_guessed: false,
                    install_date: None,
                    size: 0,
                    uninstall: None,
                    quiet_uninstall: None,
                    msi_code: None,
                    source: Source::Store { full_name: full, family: json_str(p, "PackageFamilyName") },
                })
            })
            .collect()
    })
}

pub fn list_all() -> Vec<Program> {
    let store = std::thread::spawn(list_store);
    let mut v = list_desktop();
    v.extend(store.join().unwrap_or_default());
    v.sort_by_key(|p| p.name.to_lowercase());
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pretty_names() {
        assert_eq!(pretty_package_name("Microsoft.XboxGamingOverlay"), "Xbox Gaming Overlay");
        assert_eq!(pretty_package_name("Clipchamp.Clipchamp"), "Clipchamp");
        assert_eq!(pretty_package_name("Microsoft.UI.Xaml.2.8"), "UI Xaml 2 8");
        assert_eq!(pretty_package_name("Microsoft.BingNews"), "Bing News");
        assert_eq!(pretty_package_name("MSTeams"), "MS Teams");
    }

    #[test]
    fn lists_some_desktop_programs() {
        let v = list_desktop();
        assert!(!v.is_empty());
        assert!(v.iter().all(|p| !p.name.is_empty()));
    }
}
