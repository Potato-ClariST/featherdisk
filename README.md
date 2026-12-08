# FeatherDisk

[English](#english) | [繁體中文](#繁體中文)

Fast, lightweight portable disk cleaner for Windows 10 / 11 (~2 MB single `.exe`, ~15 MB RAM). No installer, no runtime (static CRT; uses only DLLs shipped with Windows).

輕量、便攜的 Windows 10 / 11 磁碟清理工具（單一 `.exe` 約 2 MB、執行記憶體約 15 MB），免安裝、免額外運行庫，提供繁體中文與英文介面。

## Download / 下載

- **Direct Download (Windows x64) / 直接下載**: [`FeatherDisk.exe` (Latest Release)](https://github.com/potato-clarist-lab/featherdisk/releases/latest/download/FeatherDisk.exe)
- **All Releases / 所有版本**: [GitHub Releases](https://github.com/potato-clarist-lab/featherdisk/releases/latest)
- **SHA-256 Checksums / 校驗碼**: [`SHA256SUMS.txt`](https://github.com/potato-clarist-lab/featherdisk/releases/latest/download/SHA256SUMS.txt)

---

## English

### Overview

FeatherDisk is a single-binary portable utility built in Rust with `egui` and a custom pure-CPU Win32 GDI software rasterizer (no GPU driver DLLs or VRAM overhead). It runs as a standard user by default; clicking **Restart as administrator** unlocks system caches and instant NTFS MFT scanning.

### Features

| Page | What it does |
| --- | --- |
| Cleanup | Temp files, Windows Update cache, Delivery Optimization, error reports, crash dumps, GPU shader caches, thumbnail cache, old logs, Recycle Bin, app caches (Discord, Slack, VS Code, Teams, Spotify, Steam, npm, pip). Plus installers, archives, and disk images on **every drive** (fixed and USB): off by default, reviewed file by file, moved to the Recycle Bin |
| Browsers | Cache of Chrome, Edge, Brave, Vivaldi, Opera (GX), Arc, Yandex, and Firefox across all profiles. Never touches cookies, passwords, history, or bookmarks |
| Disk usage | Folder tree, top 1000 largest files, and file types. As admin on NTFS it reads the Master File Table directly (WizTree-style); otherwise uses a parallel `FindFirstFileExW` walk |
| Duplicates | Size → 64 KB xxh3 prefix → full BLAKE3 hash; hard links and cloud-only (OneDrive) files excluded |
| Uninstaller | Desktop programs (Uninstall keys) and Store apps. Runs the program's own uninstaller (batch silent mode where supported), then lists leftover folders, shortcuts, services, processes, and registry keys. **Force remove** skips a broken uninstaller. Files go to the Recycle Bin; registry keys are exported to `.reg` before deletion. Also finds leftovers of already-removed programs and orphaned `C:\Windows\Installer` packages (admin) |

### Safety

- Junk is deleted only *inside* each rule's folder; the folder itself is kept.
- Symlinks / junctions are never followed or deleted.
- Windows, Program Files, user profile roots, etc. are hard-protected (`crates/core/src/safety.rs`).
- Temp files younger than 24 hours are skipped; locked files are skipped.
- Large files, duplicates, installers, and archives are moved to the Recycle Bin by default.
- The installer / archive search skips system folders, AppData, game libraries (Steam, Epic, Riot…), and developer caches (`node_modules`, `.git`…), where archives belong to installed programs.
- Every deletion is logged to `%LOCALAPPDATA%\FeatherDisk\logs`.
- Settings are stored in `%APPDATA%\FeatherDisk\settings.json`.

### Build from Source

Requires Rust (MSVC toolchain) and Visual Studio Build Tools (C++).

```powershell
cargo build --release
# -> target\release\FeatherDisk.exe
cargo test --workspace
```

Read-only check of program listing and leftover detection (nothing is removed):

```powershell
cargo run --release -p featherdisk-core --example programs -- 7-zip
```

Compare scan methods on a drive (run elevated for MFT):

```powershell
cargo run --release -p featherdisk-core --example bench -- C
```

### Layout

- `crates/core` (`featherdisk-core`) – disk rules, parallel scanner, NTFS MFT reader, duplicate detection, deletion, and safety guards (`opt-level = 3`)
- `crates/sw-render` (`featherdisk-sw-render`) – pure-CPU banded Win32 GDI software rasterizer (`opt-level = 3`)
- `crates/app` (`featherdisk-app`) – `winit` + `egui` GUI (`opt-level = "z"`); `build.rs` generates the feather icon and embeds manifest + version info

---

## 繁體中文

### 簡介

**FeatherDisk** 是一款專為 Windows 10 / 11 設計的極輕量單一執行檔磁碟清理與空間分析工具。採用 Rust 開發，並搭配自家純 CPU Win32 GDI 軟件光柵器（無需載入 GPU 驅動 DLL，亦無 VRAM 額外佔用），體積僅約 **2 MB**、靜態連結無需任何運行庫，解壓即用。

預設以標準使用者身分執行；點擊右上角「**以管理員身分重新啟動**」即可解鎖系統級快取清理（例如 Windows Update）與 NTFS MFT 極速掃描。

### 下載與使用

1. 前往 [GitHub Releases](https://github.com/potato-clarist-lab/featherdisk/releases/latest) 或直接下載 [`FeatherDisk.exe`](https://github.com/potato-clarist-lab/featherdisk/releases/latest/download/FeatherDisk.exe)。
2. 免安裝直接雙擊執行即可（如需核對檔案完整性，可參考同頁面的 [`SHA256SUMS.txt`](https://github.com/potato-clarist-lab/featherdisk/releases/latest/download/SHA256SUMS.txt)）。
3. 介面預設跟隨 Windows 語言自動切換繁體中文／英文，亦可隨時在右上角或「設定」頁面手動切換。

### 主要功能

| 頁面 | 功能說明 |
| --- | --- |
| 一鍵清理 | 清理系統暫存檔、Windows Update 快取、傳遞最佳化（Delivery Optimization）、錯誤報告、當機傾印（Crash Dumps）、GPU 著色器快取、縮圖快取、舊日誌、資源回收筒，以及常見應用程式快取（Discord、Slack、VS Code、Teams、Spotify、Steam、npm、pip）。亦可掃描**所有磁碟機**（內置及 USB）中的安裝檔、壓縮檔與磁碟映像檔（預設不勾選，逐個檢視後移至資源回收筒） |
| 瀏覽器 | 清理 Chrome、Edge、Brave、Vivaldi、Opera（GX）、Arc、Yandex、Firefox 所有設定檔（Profile）的快取；絕不碰觸 Cookie、密碼、瀏覽紀錄或書籤 |
| 空間分析 | 資料夾樹狀結構、前 1000 大檔案與檔案類型分佈。在 NTFS 磁區以管理員執行時直接讀取主檔案表 MFT（WizTree 級速度）；標準權限下使用多執行緒 `FindFirstFileExW` 掃描 |
| 重複檔案 | 先依檔案大小篩選 → 64 KB xxh3 前綴雜湊 → 完整 BLAKE3 雜湊精確比對；自動排除硬連結（Hard Links）與僅雲端檔案（OneDrive） |
| 程式移除 | 列出傳統桌面程式（Uninstall 機碼）與 Microsoft Store App。會先執行程式自帶的解除安裝程式（批次模式支援靜默移除），完成後再列出殘留資料夾、捷徑、服務、背景程序與登錄檔機碼；「**強制移除**」可跳過已損壞的解除安裝程式。檔案移至資源回收筒，登錄檔機碼刪除前會先匯出 `.reg` 備份。另支援掃描已移除程式殘留，以及孤立的 `C:\Windows\Installer` 安裝包（需管理員權限） |

### 安全機制

- 只刪除規則目錄**裡面**的暫存與垃圾檔案，保留原本資料夾結構。
- 絕不跟隨或刪除符號連結（Symlink / Junction），避免誤刪跨磁區目錄。
- Windows、Program Files、使用者設定檔根目錄等系統關鍵路徑受硬性保護（見 `crates/core/src/safety.rs`）。
- 自動跳過 24 小時內建立的暫存檔以及被佔用鎖定的檔案。
- 大型檔案、重複檔案、安裝程式與壓縮檔預設移至**資源回收筒**而非直接永久刪除。
- 搜尋安裝程式／壓縮檔時會主動排除系統資料夾、AppData、遊戲庫（Steam、Epic、Riot 等）及開發快取（`node_modules`、`.git` 等）。
- 所有刪除操作均記錄於 `%LOCALAPPDATA%\FeatherDisk\logs`。
- 個人設定儲存在 `%APPDATA%\FeatherDisk\settings.json`。

### 自行編譯

需安裝 Rust（MSVC 工具鏈）及 Visual Studio Build Tools（C++ 桌面開發元件）。

```powershell
cargo build --release
# 產出執行檔 -> target\release\FeatherDisk.exe
cargo test --workspace
```

唯讀測試程式清單與殘留偵測（不會刪除任何內容）：

```powershell
cargo run --release -p featherdisk-core --example programs -- 7-zip
```

比較磁碟掃描效能（以系統管理員身分執行可測試 MFT 模式）：

```powershell
cargo run --release -p featherdisk-core --example bench -- C
```

### 專案結構

- `crates/core`（`featherdisk-core`）：所有磁碟掃描、規則、MFT 解析、重複檔案、安全防護與刪除邏輯（`opt-level = 3`）
- `crates/sw-render`（`featherdisk-sw-render`）：純 CPU 分帶式 Win32 GDI 軟件光柵器（`opt-level = 3`）
- `crates/app`（`featherdisk-app`）：`winit` + `egui` 圖形介面（`opt-level = "z"`）；`build.rs` 內建程式繪製羽毛圖示並嵌入 Manifest 與版本資訊
