//! Browser cache detection. Only caches are touched: never cookies, history,
//! passwords, bookmarks or site data.

use crate::rules::{env_dir, Category, Group, Target, Title};
use crate::win::from_wide;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};

enum Base {
    Local(&'static str),
    Roaming(&'static str),
}

struct Chromium {
    id: &'static str,
    name: &'static str,
    exe: &'static str,
    base: Base,
}

const CHROMIUM: &[Chromium] = &[
    Chromium { id: "chrome", name: "Google Chrome", exe: "chrome.exe", base: Base::Local(r"Google\Chrome\User Data") },
    Chromium { id: "edge", name: "Microsoft Edge", exe: "msedge.exe", base: Base::Local(r"Microsoft\Edge\User Data") },
    Chromium { id: "brave", name: "Brave", exe: "brave.exe", base: Base::Local(r"BraveSoftware\Brave-Browser\User Data") },
    Chromium { id: "vivaldi", name: "Vivaldi", exe: "vivaldi.exe", base: Base::Local(r"Vivaldi\User Data") },
    Chromium { id: "opera", name: "Opera", exe: "opera.exe", base: Base::Local(r"Opera Software\Opera Stable") },
    Chromium { id: "opera_gx", name: "Opera GX", exe: "opera.exe", base: Base::Local(r"Opera Software\Opera GX Stable") },
    Chromium { id: "chromium", name: "Chromium", exe: "chrome.exe", base: Base::Local(r"Chromium\User Data") },
    Chromium { id: "arc", name: "Arc", exe: "arc.exe", base: Base::Local(r"Packages\TheBrowserCompany.Arc_ttt1ap7aakyb4\LocalCache\Local\Arc\User Data") },
    Chromium { id: "yandex", name: "Yandex", exe: "browser.exe", base: Base::Local(r"Yandex\YandexBrowser\User Data") },
    Chromium { id: "opera_roaming", name: "Opera (roaming)", exe: "opera.exe", base: Base::Roaming(r"Opera Software\Opera Stable") },
];

/// Cache folders inside a Chromium profile (or its User Data folder).
const CHROMIUM_CACHES: &[&str] = &[
    "Cache",
    "Code Cache",
    "GPUCache",
    "DawnCache",
    "DawnGraphiteCache",
    "DawnWebGPUCache",
    "GraphiteDawnCache",
    "ShaderCache",
    "GrShaderCache",
    r"Service Worker\ScriptCache",
];

const FIREFOX_CACHES: &[&str] = &["cache2", "startupCache", "thumbnails", "jumpListCache"];

/// Lowercase exe names of running processes.
pub fn running_processes() -> HashSet<String> {
    let mut set = HashSet::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return set;
        }
        let mut e: PROCESSENTRY32W = std::mem::zeroed();
        e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        if Process32FirstW(snap, &mut e) != 0 {
            loop {
                set.insert(from_wide(&e.szExeFile).to_lowercase());
                if Process32NextW(snap, &mut e) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snap);
    }
    set
}

fn cache_targets(profile: &Path, names: &[&str]) -> Vec<Target> {
    names
        .iter()
        .map(|n| profile.join(n))
        .filter(|p| p.is_dir())
        .map(|dir| Target::DirContents { dir, min_age_hours: 0, admin: false })
        .collect()
}

fn subdirs(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut v: Vec<PathBuf> = rd
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir() && !t.is_symlink()))
        .map(|e| e.path())
        .collect();
    v.sort();
    v
}

fn browser_category(id: &str, name: &str, running: bool, profiles: Vec<(String, Vec<Target>)>) -> Option<Category> {
    let profiles: Vec<_> = profiles.into_iter().filter(|(_, t)| !t.is_empty()).collect();
    if profiles.is_empty() {
        return None;
    }
    let names: Vec<String> = profiles.iter().map(|(n, _)| n.clone()).filter(|n| !n.is_empty()).collect();
    Some(Category {
        id: format!("browser:{id}"),
        group: Group::Browser,
        title: Title::Text(name.into()),
        desc_key: "cat.browser.desc",
        default_on: true,
        targets: profiles.into_iter().flat_map(|(_, t)| t).collect(),
        note: (!names.is_empty()).then(|| names.join(", ")),
        running,
    })
}

pub fn categories() -> Vec<Category> {
    let running = running_processes();
    let local = env_dir("LOCALAPPDATA").unwrap_or_default();
    let roaming = env_dir("APPDATA").unwrap_or_default();
    let mut out = Vec::new();
    for b in CHROMIUM {
        let base = match b.base {
            Base::Local(p) => local.join(p),
            Base::Roaming(p) => roaming.join(p),
        };
        if !base.is_dir() {
            continue;
        }
        // The base folder itself holds shared caches (and is the profile for Opera).
        let mut profiles = vec![(String::new(), cache_targets(&base, CHROMIUM_CACHES))];
        for p in subdirs(&base) {
            let t = cache_targets(&p, CHROMIUM_CACHES);
            if !t.is_empty() {
                // Only real profiles (they have a Preferences file) get a name;
                // shared cache folders like GPUPersistentCache stay unnamed.
                let name = if p.join("Preferences").is_file() {
                    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
                } else {
                    String::new()
                };
                profiles.push((name, t));
            }
        }
        out.extend(browser_category(b.id, b.name, running.contains(b.exe), profiles));
    }
    let ff = local.join(r"Mozilla\Firefox\Profiles");
    let profiles: Vec<_> = subdirs(&ff)
        .into_iter()
        .map(|p| {
            let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let name = name.split_once('.').map(|(_, n)| n.to_string()).unwrap_or(name);
            (name, cache_targets(&p, FIREFOX_CACHES))
        })
        .collect();
    out.extend(browser_category("firefox", "Mozilla Firefox", running.contains("firefox.exe"), profiles));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_chromium_profiles() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join(r"Default\Cache\Cache_Data")).unwrap();
        std::fs::create_dir_all(d.path().join(r"Profile 1\Code Cache")).unwrap();
        std::fs::create_dir_all(d.path().join(r"Default\Network")).unwrap();
        let t: Vec<_> = subdirs(d.path()).iter().flat_map(|p| cache_targets(p, CHROMIUM_CACHES)).collect();
        assert_eq!(t.len(), 2);
    }

    #[test]
    fn process_list_contains_self() {
        let me = std::env::current_exe().unwrap();
        let name = me.file_name().unwrap().to_string_lossy().to_lowercase();
        assert!(running_processes().contains(&name));
    }
}
