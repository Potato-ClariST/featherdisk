//! What counts as junk. Each category is a list of targets; the GUI shows one
//! checkbox per category.

use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Group {
    System,
    Apps,
    Browser,
}

#[derive(Clone, Debug)]
pub enum Title {
    /// Translation key, looked up by the GUI.
    Key(&'static str),
    /// Literal text (e.g. a browser name).
    Text(String),
}

#[derive(Clone, Debug)]
pub enum Target {
    /// Everything inside `dir` (recursively), never `dir` itself.
    DirContents { dir: PathBuf, min_age_hours: u64, admin: bool },
    /// Files directly in `dir` whose name matches a `*`/`?` wildcard.
    Files { dir: PathBuf, pattern: &'static str, min_age_hours: u64, admin: bool },
    /// One file.
    File { path: PathBuf, admin: bool },
    RecycleBin,
}

impl Target {
    pub fn needs_admin(&self) -> bool {
        match self {
            Target::DirContents { admin, .. } | Target::Files { admin, .. } | Target::File { admin, .. } => *admin,
            Target::RecycleBin => false,
        }
    }
    /// Folder that every deleted path must lie inside.
    pub fn root(&self) -> Option<PathBuf> {
        match self {
            Target::DirContents { dir, .. } | Target::Files { dir, .. } => Some(dir.clone()),
            Target::File { path, .. } => path.parent().map(|p| p.to_path_buf()),
            Target::RecycleBin => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Category {
    pub id: String,
    pub group: Group,
    pub title: Title,
    /// Translation key for the description.
    pub desc_key: &'static str,
    pub default_on: bool,
    pub targets: Vec<Target>,
    /// Extra text shown under the title (e.g. browser profiles).
    pub note: Option<String>,
    /// Set for browsers that are running right now.
    pub running: bool,
}

impl Category {
    /// Every target needs admin rights.
    pub fn admin_only(&self) -> bool {
        !self.targets.is_empty() && self.targets.iter().all(Target::needs_admin)
    }
    pub fn some_admin(&self) -> bool {
        self.targets.iter().any(Target::needs_admin)
    }
}

pub fn env_dir(var: &str) -> Option<PathBuf> {
    std::env::var_os(var).map(PathBuf::from)
}

fn cat(id: &str, group: Group, key: &'static str, desc: &'static str, on: bool, targets: Vec<Target>) -> Category {
    Category {
        id: id.into(),
        group,
        title: Title::Key(key),
        desc_key: desc,
        default_on: on,
        targets,
        note: None,
        running: false,
    }
}

fn dir(path: PathBuf, min_age_hours: u64, admin: bool) -> Target {
    Target::DirContents { dir: path, min_age_hours, admin }
}

pub fn system_categories() -> Vec<Category> {
    let local = env_dir("LOCALAPPDATA").unwrap_or_default();
    let win = env_dir("SystemRoot").unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let pdata = env_dir("ProgramData").unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
    let temp = std::env::temp_dir();
    let mut v = vec![
        // Files younger than a day may belong to a running installer.
        cat("user_temp", Group::System, "cat.user_temp", "cat.user_temp.desc", true, vec![dir(temp, 24, false)]),
        cat("win_temp", Group::System, "cat.win_temp", "cat.win_temp.desc", true, vec![dir(win.join("Temp"), 24, true)]),
        cat(
            "wu_cache",
            Group::System,
            "cat.wu_cache",
            "cat.wu_cache.desc",
            true,
            vec![dir(win.join(r"SoftwareDistribution\Download"), 0, true)],
        ),
        cat(
            "delivery_opt",
            Group::System,
            "cat.delivery_opt",
            "cat.delivery_opt.desc",
            true,
            vec![dir(
                win.join(r"ServiceProfiles\NetworkService\AppData\Local\Microsoft\Windows\DeliveryOptimization\Cache"),
                0,
                true,
            )],
        ),
        cat(
            "wer",
            Group::System,
            "cat.wer",
            "cat.wer.desc",
            true,
            vec![
                dir(local.join(r"Microsoft\Windows\WER\ReportArchive"), 0, false),
                dir(local.join(r"Microsoft\Windows\WER\ReportQueue"), 0, false),
                dir(pdata.join(r"Microsoft\Windows\WER\ReportArchive"), 0, true),
                dir(pdata.join(r"Microsoft\Windows\WER\ReportQueue"), 0, true),
            ],
        ),
        cat(
            "crash_dumps",
            Group::System,
            "cat.crash_dumps",
            "cat.crash_dumps.desc",
            true,
            vec![
                dir(local.join("CrashDumps"), 0, false),
                dir(win.join("Minidump"), 0, true),
                Target::File { path: win.join("MEMORY.DMP"), admin: true },
                dir(win.join("LiveKernelReports"), 0, true),
            ],
        ),
        cat(
            "shader_cache",
            Group::System,
            "cat.shader_cache",
            "cat.shader_cache.desc",
            true,
            vec![
                dir(local.join("D3DSCache"), 0, false),
                dir(local.join(r"NVIDIA\DXCache"), 0, false),
                dir(local.join(r"NVIDIA\GLCache"), 0, false),
                dir(local.join(r"AMD\DxCache"), 0, false),
                dir(local.join(r"AMD\DxcCache"), 0, false),
                dir(local.join(r"Intel\ShaderCache"), 0, false),
            ],
        ),
        cat(
            "inet_cache",
            Group::System,
            "cat.inet_cache",
            "cat.inet_cache.desc",
            true,
            vec![dir(local.join(r"Microsoft\Windows\INetCache"), 0, false)],
        ),
        cat(
            "thumbcache",
            Group::System,
            "cat.thumbcache",
            "cat.thumbcache.desc",
            false,
            vec![
                Target::Files {
                    dir: local.join(r"Microsoft\Windows\Explorer"),
                    pattern: "thumbcache_*.db",
                    min_age_hours: 0,
                    admin: false,
                },
                Target::Files {
                    dir: local.join(r"Microsoft\Windows\Explorer"),
                    pattern: "iconcache_*.db",
                    min_age_hours: 0,
                    admin: false,
                },
            ],
        ),
        cat(
            "win_logs",
            Group::System,
            "cat.win_logs",
            "cat.win_logs.desc",
            false,
            vec![
                Target::Files { dir: win.join(r"Logs\CBS"), pattern: "*.log", min_age_hours: 24 * 7, admin: true },
                Target::Files { dir: win.join(r"Logs\CBS"), pattern: "*.cab", min_age_hours: 24 * 7, admin: true },
                Target::Files { dir: win.join(r"Logs\DISM"), pattern: "*.log", min_age_hours: 24 * 7, admin: true },
                Target::Files { dir: win.join("Panther"), pattern: "*.log", min_age_hours: 24 * 7, admin: true },
            ],
        ),
        cat("recycle_bin", Group::System, "cat.recycle_bin", "cat.recycle_bin.desc", false, vec![Target::RecycleBin]),
    ];
    for c in &mut v {
        c.targets.retain(target_exists);
    }
    v.retain(|c| !c.targets.is_empty());
    v
}

pub fn app_categories() -> Vec<Category> {
    let local = env_dir("LOCALAPPDATA").unwrap_or_default();
    let roaming = env_dir("APPDATA").unwrap_or_default();
    let electron = |base: PathBuf| -> Vec<Target> {
        ["Cache", "Code Cache", "GPUCache", "DawnCache", "DawnGraphiteCache", "DawnWebGPUCache"]
            .iter()
            .map(|d| dir(base.join(d), 0, false))
            .collect()
    };
    let mut v = vec![
        cat("discord", Group::Apps, "cat.discord", "cat.electron.desc", true, electron(roaming.join("discord"))),
        cat("slack", Group::Apps, "cat.slack", "cat.electron.desc", true, electron(roaming.join("Slack"))),
        cat("vscode", Group::Apps, "cat.vscode", "cat.electron.desc", true, {
            let mut t = electron(roaming.join("Code"));
            t.push(dir(roaming.join(r"Code\CachedData"), 0, false));
            t
        }),
        cat("spotify", Group::Apps, "cat.spotify", "cat.spotify.desc", true, vec![dir(local.join(r"Spotify\Data"), 0, false)]),
        cat("steam", Group::Apps, "cat.steam", "cat.steam.desc", true, vec![dir(local.join(r"Steam\htmlcache"), 0, false)]),
        cat(
            "teams",
            Group::Apps,
            "cat.teams",
            "cat.electron.desc",
            true,
            electron(local.join(r"Packages\MSTeams_8wekyb3d8bbwe\LocalCache\Microsoft\MSTeams\EBWebView\Default")),
        ),
        cat("npm", Group::Apps, "cat.npm", "cat.devcache.desc", false, vec![dir(local.join(r"npm-cache"), 0, false)]),
        cat("pip", Group::Apps, "cat.pip", "cat.devcache.desc", false, vec![dir(local.join(r"pip\cache"), 0, false)]),
    ];
    for c in &mut v {
        c.targets.retain(target_exists);
    }
    v.retain(|c| !c.targets.is_empty());
    v
}

fn target_exists(t: &Target) -> bool {
    match t {
        Target::DirContents { dir, .. } | Target::Files { dir, .. } => dir.is_dir(),
        Target::File { path, .. } => path.is_file() || path.parent().is_some_and(|p| p.is_dir()),
        Target::RecycleBin => true,
    }
}

/// System + app + browser categories that exist on this machine.
pub fn all() -> Vec<Category> {
    let mut v = system_categories();
    v.extend(app_categories());
    v.extend(crate::browser::categories());
    v
}

/// Case-insensitive `*` / `?` wildcard match.
pub fn wildcard_match(pattern: &str, name: &str) -> bool {
    if pattern.is_ascii() && name.is_ascii() {
        let p = pattern.as_bytes();
        let n = name.as_bytes();
        let (mut pi, mut ni) = (0, 0);
        let (mut star, mut mark) = (None, 0);
        while ni < n.len() {
            if pi < p.len() && (p[pi] == b'?' || p[pi].eq_ignore_ascii_case(&n[ni])) {
                pi += 1;
                ni += 1;
            } else if pi < p.len() && p[pi] == b'*' {
                star = Some(pi);
                mark = ni;
                pi += 1;
            } else if let Some(s) = star {
                pi = s + 1;
                mark += 1;
                ni = mark;
            } else {
                return false;
            }
        }
        return p[pi..].iter().all(|&b| b == b'*');
    }

    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    let n: Vec<char> = name.to_lowercase().chars().collect();
    let (mut pi, mut ni) = (0, 0);
    let (mut star, mut mark) = (None, 0);
    while ni < n.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == n[ni]) {
            pi += 1;
            ni += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ni;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ni = mark;
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcard() {
        assert!(wildcard_match("thumbcache_*.db", "thumbcache_256.db"));
        assert!(wildcard_match("thumbcache_*.db", "THUMBCACHE_idx.DB"));
        assert!(!wildcard_match("thumbcache_*.db", "thumbcache_256.dbx"));
        assert!(wildcard_match("*.log", "CBS.log"));
        assert!(wildcard_match("a?c", "abc"));
        assert!(!wildcard_match("a?c", "ac"));
        assert!(wildcard_match("*測試*.txt", "my測試file.TXT"));
        assert!(!wildcard_match("測試?", "測試ab"));
    }

    #[test]
    fn system_rules_exist_and_have_temp() {
        let cats = system_categories();
        assert!(cats.iter().any(|c| c.id == "user_temp"));
        assert!(cats.iter().any(|c| c.id == "recycle_bin"));
    }
}
