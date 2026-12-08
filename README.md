# FeatherDisk

Fast, lightweight portable disk cleaner for Windows 10 / 11 (~2 MB single `.exe`, ~13 MB RAM). No installer, no runtime
(static CRT; it only uses DLLs that ship with Windows). Traditional Chinese + English UI.

## Features

| Page | What it does |
| --- | --- |
| 一鍵清理 / Cleanup | Temp files, Windows Update cache, Delivery Optimization, error reports, crash dumps, GPU shader caches, thumbnail cache, old logs, Recycle Bin, app caches (Discord, Slack, VS Code, Teams, Spotify, Steam, npm, pip). Plus installers, archives and disk images on **every drive** (fixed and USB): off by default, reviewed file by file, moved to the Recycle Bin |
| 瀏覽器 / Browsers | Cache of Chrome, Edge, Brave, Vivaldi, Opera (GX), Arc, Yandex, Firefox, all profiles. Never touches cookies, passwords, history or bookmarks |
| 空間分析 / Disk usage | Folder tree, top 1000 largest files, file types. As admin on NTFS it reads the Master File Table directly (WizTree-style); otherwise a parallel `FindFirstFileExW` walk |
| 重複檔案 / Duplicates | Size → 64 KB xxh3 prefix → full BLAKE3; hard links and cloud-only (OneDrive) files excluded |
| 程式移除 / Uninstaller | Desktop programs (Uninstall keys) and Store apps. Runs the program's own uninstaller (batch: silent where supported), then lists leftover folders, shortcuts, services, processes and registry keys. **Force remove** skips a broken uninstaller. Files go to the Recycle Bin; registry keys are exported to `.reg` before deletion. Also finds leftovers of already-removed programs and orphaned `C:\Windows\Installer` packages (admin) |

Runs as a normal user. "Restart as administrator" unlocks system caches and the MFT scan.

## Safety

- Junk is deleted only *inside* each rule's folder; the folder itself is kept.
- Symlinks / junctions are never followed or deleted.
- Windows, Program Files, profile roots etc. are hard-protected (`crates/core/src/safety.rs`).
- Temp files younger than 24 h are skipped; locked files are skipped.
- Large / duplicate files, installers and archives go to the Recycle Bin by default.
- The installer / archive search skips system folders, AppData, game libraries (Steam, Epic, Riot…)
  and developer caches (node_modules, .git…), where archives belong to installed programs.
- Every deletion is logged to `%LOCALAPPDATA%\FeatherDisk\logs`.

## Build

Needs Rust (MSVC toolchain) and Visual Studio Build Tools (C++).

```powershell
cargo build --release
# -> target\release\FeatherDisk.exe
cargo test
```

Read-only check of program listing and leftover detection (nothing is removed):

```powershell
cargo run --release -p featherdisk-core --example programs -- 7-zip
```

Compare scan methods on a drive (run elevated for MFT):

```powershell
cargo run --release -p featherdisk-core --example bench -- C
```

Rendering uses a built-in pure-CPU software rasterizer with Win32 GDI presentation (no GPU
driver DLLs or VRAM overhead).

## Layout

- `crates/core` – all disk logic (rules, scan, MFT reader, duplicates, deletion, safety), unit tested
- `crates/sw-render` – pure-CPU banded GDI software rasterizer (`opt-level = 3`)
- `crates/app` – egui GUI (`opt-level = "z"`); `build.rs` draws the feather icon and embeds manifest + version info
