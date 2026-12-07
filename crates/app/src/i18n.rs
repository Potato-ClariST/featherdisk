//! Traditional Chinese / English strings.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Debug)]
pub enum Lang {
    Zh,
    En,
}

impl Default for Lang {
    fn default() -> Self {
        Lang::detect()
    }
}

impl Lang {
    /// Chinese when Windows' locale is any zh-*.
    pub fn detect() -> Lang {
        use windows_sys::Win32::Globalization::GetUserDefaultLocaleName;
        let mut buf = [0u16; 85];
        let n = unsafe { GetUserDefaultLocaleName(buf.as_mut_ptr(), buf.len() as i32) };
        let name = String::from_utf16_lossy(&buf[..(n.max(1) - 1) as usize]);
        if name.to_lowercase().starts_with("zh") {
            Lang::Zh
        } else {
            Lang::En
        }
    }

    pub fn other(self) -> Lang {
        match self {
            Lang::Zh => Lang::En,
            Lang::En => Lang::Zh,
        }
    }
}

pub fn t(lang: Lang, key: &str) -> &'static str {
    let (zh, en) = match key {
        // top bar / nav
        "admin.on" => ("🛡 管理員模式", "🛡 Administrator"),
        "admin.off" => ("標準使用者", "Standard user"),
        "admin.restart" => ("🛡 以管理員身分重新啟動", "🛡 Restart as administrator"),
        "admin.restart.tip" => (
            "解鎖系統快取清理（Windows Update、系統 Temp 等）同 MFT 極速掃描",
            "Unlocks system caches (Windows Update, system Temp…) and the instant MFT scan",
        ),
        "admin.failed" => ("未能取得管理員權限", "Could not get administrator rights"),
        "nav.cleanup" => ("一鍵清理", "Cleanup"),
        "nav.browser" => ("瀏覽器", "Browsers"),
        "nav.analyzer" => ("空間分析", "Disk usage"),
        "nav.dupes" => ("重複檔案", "Duplicates"),
        "nav.settings" => ("設定", "Settings"),
        "err.crash" => ("發生內部錯誤，請再試一次", "Something went wrong, please try again"),

        // buttons
        "btn.cancel" => ("取消", "Cancel"),
        "btn.clean" => ("清理", "Clean"),
        "btn.clean_now" => ("🗑  立即清理", "🗑  Clean now"),
        "btn.rescan" => ("🔃 重新掃描", "🔃 Rescan"),
        "btn.all" => ("全選", "All"),
        "btn.none" => ("全不選", "None"),
        "btn.delete" => ("刪除", "Delete"),
        "btn.delete_selected" => ("🗑 刪除已選 ({n} · {size})", "🗑 Delete selected ({n} · {size})"),
        "btn.remove" => ("移除", "Remove"),

        // junk pages
        "cleanup.title" => ("一鍵清理", "Cleanup"),
        "cleanup.subtitle" => (
            "清除暫存檔、系統同應用程式快取。所有磁碟上嘅安裝檔同壓縮檔要你揀咗先會刪。",
            "Removes temporary files and system / app caches. Installers and archives on all drives are only removed when you select them.",
        ),
        "browser.title" => ("瀏覽器快取", "Browser caches"),
        "browser.subtitle" => ("清除各瀏覽器同所有設定檔嘅快取。", "Clears the cache of every browser and profile."),
        "browser.safe" => (
            "✔ 只會清除快取，唔會刪除 Cookies、密碼、瀏覽記錄或書籤。",
            "✔ Only caches are removed. Cookies, passwords, history and bookmarks are kept.",
        ),
        "browser.running" => (
            "⚠ {list} 運行緊：使用中嘅檔案會被略過，建議先關閉瀏覽器。",
            "⚠ {list} running: files in use will be skipped. Close the browser for best results.",
        ),
        "browser.none" => ("搵唔到已安裝嘅瀏覽器。", "No installed browsers found."),
        "group.system" => ("系統", "System"),
        "group.apps" => ("應用程式", "Applications"),
        "group.browser" => ("瀏覽器", "Browsers"),
        "badge.admin" => ("🛡 需要管理員", "🛡 Admin only"),
        "badge.partial_admin" => ("部分項目需要管理員", "Some items need admin"),
        "badge.running" => ("運行中", "Running"),
        "badge.mft" => ("⚡ MFT 極速", "⚡ MFT instant"),
        "badge.walker" => ("標準掃描", "Standard scan"),
        "badge.partial" => ("已取消（部分結果）", "Cancelled (partial)"),
        "disk.free" => ("可用 {size}", "{size} free"),
        "disk.used" => ("已使用 {used} / 共 {total}", "{used} used of {total}"),
        "junk.done" => ("清理完成，釋放咗 {size}", "Done, freed {size}"),
        "junk.confirm.title" => ("確認清理", "Confirm cleanup"),
        "junk.confirm" => (
            "將會永久刪除 {n} 個項目，釋放約 {size}。\n使用中嘅檔案會自動略過。此操作無法復原。",
            "{n} items (about {size}) will be permanently deleted.\nFiles in use are skipped. This cannot be undone.",
        ),
        "junk.detecting" => ("偵測中…", "Detecting…"),
        "junk.none" => ("冇可清理嘅項目。", "Nothing to clean."),
        "junk.items" => ("{n} 個項目", "{n} items"),
        "junk.scanning" => ("掃描中… 已搵到 {n} 個檔案 · {size}", "Scanning… {n} files · {size}"),
        "junk.cleaning" => ("清理中…", "Cleaning…"),
        "junk.can_free" => ("可釋放", "Can free"),
        "junk.selected" => ("已選 {n} 項", "{n} selected"),
        "junk.report" => ("已釋放 {size} · 刪除咗 {n} 個項目", "Freed {size} · {n} items deleted"),
        "junk.report.skipped" => ("{n} 個檔案使用中，已略過", "{n} files in use were skipped"),

        // installers / archives on every drive
        "group.leftovers" => ("安裝檔、壓縮檔同光碟映像（所有磁碟）", "Installers, archives and disk images (all drives)"),
        "lo.note" => ("· 會移去資源回收筒，建議先檢視", "· Moved to the Recycle Bin, review first"),
        "lo.installer" => ("安裝檔", "Installers"),
        "lo.installer.desc" => (
            ".msi / .msix / .appx，Downloads 入面嘅 .exe，同埋名有 setup / install 嘅 .exe",
            ".msi / .msix / .appx, .exe files in Downloads, and .exe files named setup / install",
        ),
        "lo.archive" => ("壓縮檔", "Archives"),
        "lo.archive.desc" => (".zip / .rar / .7z / .tar / .gz 等（1 MB 以上）", ".zip / .rar / .7z / .tar / .gz etc. (1 MB and up)"),
        "lo.disk_image" => ("光碟映像", "Disk images"),
        "lo.disk_image.desc" => (".iso / .img 光碟或者磁碟映像檔", ".iso / .img disc and disk images"),
        "lo.review" => ("🔍 檢視", "🔍 Review"),
        "lo.unticked" => ("已剔走 {n} 個檔案", "{n} files unticked"),
        "lo.onedrive_note" => (
            "☁ {n} 個喺 OneDrive，預設唔剔（刪除會同步刪埋雲端）",
            "☁ {n} in OneDrive, unticked by default (deleting also removes the cloud copy)",
        ),
        "lo.onedrive_tip" => (
            "OneDrive 資料夾入面嘅檔案：刪除後 OneDrive 會同步刪除雲端副本（會先入 OneDrive 網上嘅資源回收筒）。",
            "File in a OneDrive folder: deleting it also deletes the cloud copy (it goes to the OneDrive online recycle bin first).",
        ),
        "lo.scanning" => ("搜尋所有磁碟中… 已檢查 {n} 個檔案", "Searching all drives… {n} files checked"),
        "lo.review.summary" => ("已選 {n} / {total} 個檔案 · {size}", "{n} of {total} files selected · {size}"),
        "lo.confirm.recycle" => (
            "另外將 {n} 個安裝檔 / 壓縮檔（{size}）移去資源回收筒。",
            "Also move {n} installers / archives ({size}) to the Recycle Bin.",
        ),
        "lo.confirm.permanent" => (
            "另外將會永久刪除 {n} 個安裝檔 / 壓縮檔（{size}）！",
            "Also permanently delete {n} installers / archives ({size})!",
        ),

        // categories
        "cat.user_temp" => ("使用者暫存檔", "User temporary files"),
        "cat.user_temp.desc" => ("%TEMP% 入面超過 24 小時嘅檔案", "Files in %TEMP% older than 24 hours"),
        "cat.win_temp" => ("Windows 暫存檔", "Windows temporary files"),
        "cat.win_temp.desc" => ("C:\\Windows\\Temp 入面超過 24 小時嘅檔案", "Files in C:\\Windows\\Temp older than 24 hours"),
        "cat.wu_cache" => ("Windows Update 下載快取", "Windows Update download cache"),
        "cat.wu_cache.desc" => ("已安裝更新留低嘅安裝檔", "Installer files left over from installed updates"),
        "cat.delivery_opt" => ("傳遞最佳化快取", "Delivery Optimization cache"),
        "cat.delivery_opt.desc" => ("Windows 用嚟分享更新嘅快取", "Cache Windows uses to share updates"),
        "cat.wer" => ("錯誤報告", "Error reports"),
        "cat.wer.desc" => ("Windows 錯誤報告 (WER) 封存同佇列", "Windows Error Reporting archives and queue"),
        "cat.crash_dumps" => ("當機記憶體傾印", "Crash dumps"),
        "cat.crash_dumps.desc" => ("程式同系統當機時產生嘅傾印檔", "Dump files from app and system crashes"),
        "cat.shader_cache" => ("顯示卡著色器快取", "GPU shader caches"),
        "cat.shader_cache.desc" => ("DirectX / NVIDIA / AMD / Intel 著色器快取，會自動重建", "DirectX / NVIDIA / AMD / Intel shader caches, rebuilt automatically"),
        "cat.inet_cache" => ("Internet 暫存檔", "Internet cache"),
        "cat.inet_cache.desc" => ("舊版 IE / WebView 快取", "Legacy IE / WebView cache"),
        "cat.thumbcache" => ("縮圖快取", "Thumbnail cache"),
        "cat.thumbcache.desc" => ("檔案總管縮圖同圖示快取，刪除後會慢慢重建", "Explorer thumbnail and icon caches, rebuilt over time"),
        "cat.win_logs" => ("Windows 記錄檔", "Windows log files"),
        "cat.win_logs.desc" => ("超過 7 日嘅 CBS / DISM / 安裝記錄", "CBS / DISM / setup logs older than 7 days"),
        "cat.recycle_bin" => ("資源回收筒", "Recycle Bin"),
        "cat.recycle_bin.desc" => ("清空所有磁碟嘅資源回收筒", "Empties the Recycle Bin on all drives"),
        "cat.discord" => ("Discord 快取", "Discord cache"),
        "cat.slack" => ("Slack 快取", "Slack cache"),
        "cat.vscode" => ("VS Code 快取", "VS Code cache"),
        "cat.teams" => ("Microsoft Teams 快取", "Microsoft Teams cache"),
        "cat.electron.desc" => ("網頁、程式碼同 GPU 快取，唔會影響登入同設定", "Web, code and GPU caches. Logins and settings are kept"),
        "cat.spotify" => ("Spotify 快取", "Spotify cache"),
        "cat.spotify.desc" => ("已串流歌曲嘅離線快取（唔包括已下載歌曲）", "Streaming cache (downloaded songs are kept)"),
        "cat.steam" => ("Steam 網頁快取", "Steam web cache"),
        "cat.steam.desc" => ("Steam 商店同社群頁面快取", "Store and community page cache"),
        "cat.npm" => ("npm 快取", "npm cache"),
        "cat.pip" => ("pip 快取", "pip cache"),
        "cat.devcache.desc" => ("開發工具下載快取，需要時會重新下載", "Developer package cache, re-downloaded when needed"),
        "cat.browser.desc" => ("所有設定檔嘅網頁、程式碼同 GPU 快取", "Web, code and GPU caches of all profiles"),

        // analyzer
        "analyzer.title" => ("空間分析", "Disk usage"),
        "analyzer.subtitle" => ("睇下邊啲資料夾同檔案佔用最多空間。", "See which folders and files take the most space."),
        "analyzer.reading_mft" => ("⚡ 讀取主檔案表 (MFT)…", "⚡ Reading the Master File Table…"),
        "analyzer.scanning" => ("掃描中… {n} 個檔案 · {size} · {t}", "Scanning… {n} files · {size} · {t}"),
        "analyzer.empty" => ("揀一個磁碟或者資料夾，然後撳「開始掃描」。", "Pick a drive or folder and press Scan."),
        "analyzer.pick_folder" => ("📁 選擇資料夾…", "📁 Choose folder…"),
        "analyzer.start" => ("🔍 開始掃描", "🔍 Scan"),
        "analyzer.mode_mft" => (
            "⚡ 極速模式：直接讀取 NTFS 主檔案表，通常幾秒內完成成個磁碟。",
            "⚡ Instant mode: reads the NTFS Master File Table directly, usually a few seconds per drive.",
        ),
        "analyzer.mode_walk_admin" => (
            "標準模式（多線程掃描）。以管理員身分執行可以用 MFT 極速模式。",
            "Standard mode (multi-threaded). Run as administrator for the instant MFT mode.",
        ),
        "analyzer.mode_walk" => ("標準模式（多線程掃描）", "Standard mode (multi-threaded)"),
        "analyzer.summary" => ("{files} 個檔案 · {dirs} 個資料夾 · 用時 {t}", "{files} files · {dirs} folders · {t}"),
        "analyzer.errors" => ("{n} 個資料夾無權限讀取", "{n} folders could not be read"),
        "analyzer.fallback" => ("MFT 讀取失敗，已改用標準掃描", "MFT read failed, used the standard scan"),
        "tab.tree" => ("📁 資料夾", "📁 Folders"),
        "tab.files" => ("📄 最大檔案", "📄 Largest files"),
        "tab.types" => ("📊 檔案類型", "📊 File types"),
        "tree.more_dirs" => ("… 仲有 {n} 個資料夾", "… {n} more folders"),
        "tree.small_files" => ("{n} 個較細檔案", "{n} smaller files"),
        "files.filter" => ("🔍 篩選…", "🔍 Filter…"),
        "files.top" => ("最大嘅 {n} 個檔案", "Top {n} files"),
        "col.name" => ("名稱", "Name"),
        "col.folder" => ("位置", "Location"),
        "col.size" => ("大小", "Size"),
        "col.modified" => ("修改日期", "Modified"),
        "col.type" => ("類型", "Type"),
        "col.count" => ("檔案數", "Files"),
        "col.share" => ("佔比", "Share"),
        "types.noext" => ("（無副檔名）", "(no extension)"),
        "ctx.reveal" => ("📂 喺檔案總管顯示", "📂 Show in Explorer"),
        "ctx.delete" => ("🗑 刪除", "🗑 Delete"),

        // deleting user files
        "delete.done" => ("已刪除 {n} 個檔案，釋放 {size}", "Deleted {n} files, freed {size}"),
        "delete.failed" => ("（{n} 個失敗）", " ({n} failed)"),
        "delete.confirm.title" => ("確認刪除", "Confirm delete"),
        "delete.confirm.recycle" => (
            "將 {n} 個檔案（{size}）移去資源回收筒。\n之後可以喺資源回收筒還原。",
            "Move {n} files ({size}) to the Recycle Bin.\nYou can restore them from there.",
        ),
        "delete.confirm.permanent" => (
            "將會永久刪除 {n} 個檔案（{size}）。\n此操作無法復原！",
            "{n} files ({size}) will be permanently deleted.\nThis cannot be undone!",
        ),

        // duplicates
        "dupes.title" => ("重複檔案", "Duplicate files"),
        "dupes.subtitle" => (
            "以內容比對（BLAKE3 雜湊）搵出完全相同嘅檔案，硬連結唔會當重複。",
            "Finds identical files by content (BLAKE3 hash). Hard links are not counted.",
        ),
        "dupes.phase1" => ("1/3 列出檔案… {n} 個", "1/3 Listing files… {n}"),
        "dupes.phase2" => ("2/3 快速比對檔案開頭…", "2/3 Comparing file headers…"),
        "dupes.phase3" => ("3/3 完整比對內容… 已讀取 {size}", "3/3 Comparing full contents… {size} read"),
        "dupes.empty" => ("揀要搜尋嘅資料夾，然後撳「開始搜尋」。", "Choose folders to search and press Search."),
        "dupes.none" => ("🎉 冇搵到重複檔案！", "🎉 No duplicates found!"),
        "dupes.where" => ("搜尋位置", "Search in"),
        "dupes.add_folder" => ("＋ 新增資料夾", "＋ Add folder"),
        "dupes.min_size" => ("最小檔案大小", "Minimum size"),
        "dupes.start" => ("🔍 開始搜尋", "🔍 Search"),
        "dupes.found" => ("搵到 {n} 組重複檔案", "{n} groups of duplicates"),
        "dupes.wasted" => ("可釋放 {size}", "{size} can be freed"),
        "dupes.auto" => ("自動選擇", "Auto select"),
        "dupes.auto.tip" => ("每組保留最舊嘅一份，選擇其餘副本", "Keep the oldest copy in each group, select the rest"),
        "dupes.keep_one" => ("每組最少要保留一份", "Keep at least one copy in each group"),
        "min.any" => ("全部", "Any"),

        // settings
        "settings.title" => ("設定", "Settings"),
        "settings.subtitle" => ("語言、刪除方式同權限。", "Language, delete behaviour and permissions."),
        "settings.lang" => ("語言 / Language", "Language / 語言"),
        "settings.delete_mode" => ("刪除大型檔案 / 重複檔案時", "When deleting large or duplicate files"),
        "settings.recycle" => ("移去資源回收筒（建議）", "Move to the Recycle Bin (recommended)"),
        "settings.permanent" => ("永久刪除", "Delete permanently"),
        "settings.delete_mode.note" => (
            "垃圾檔同快取一律永久刪除。系統資料夾（Windows、Program Files）永遠受保護。",
            "Junk and caches are always deleted permanently. System folders (Windows, Program Files) are always protected.",
        ),
        "settings.admin" => ("權限", "Permissions"),
        "settings.admin.on" => ("✔ 以管理員身分運行中：所有功能已解鎖。", "✔ Running as administrator: everything is unlocked."),
        "settings.admin.off" => (
            "以標準使用者運行中。系統快取清理同 MFT 極速掃描需要管理員權限。",
            "Running as a standard user. System caches and the instant MFT scan need administrator rights.",
        ),
        "settings.logs" => ("刪除記錄", "Deletion log"),
        "settings.open_logs" => ("📂 開啟記錄資料夾", "📂 Open log folder"),
        "settings.about" => (
            "單一執行檔，唔使安裝，支援 Windows 10 / 11。以 Rust + egui 構建。",
            "Single portable exe for Windows 10 / 11. Built with Rust + egui.",
        ),
        _ => {
            debug_assert!(false, "missing translation: {key}");
            ("⟨?⟩", "⟨?⟩")
        }
    };
    match lang {
        Lang::Zh => zh,
        Lang::En => en,
    }
}
