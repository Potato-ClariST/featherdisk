//! Use Windows' own fonts: Segoe UI for Latin text and Microsoft JhengHei for
//! Chinese, mapped read-only from disk so they stay out of Private Working Set.

use egui::{FontData, FontDefinitions, FontFamily};
use std::os::windows::io::AsRawHandle;
use std::path::PathBuf;
use std::sync::Arc;
use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::System::Memory::{CreateFileMappingW, MapViewOfFile, FILE_MAP_READ, PAGE_READONLY};

fn font_dir() -> PathBuf {
    std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows")).join("Fonts")
}

/// Map a system font file read-only for the lifetime of the process.
/// Falls back to reading into owned memory if mapping fails.
fn load(name: &str) -> Option<FontData> {
    let path = font_dir().join(name);
    if let Ok(file) = std::fs::File::open(&path) {
        if let Ok(meta) = file.metadata() {
            let len = meta.len();
            if len > 0 && len <= isize::MAX as u64 {
                unsafe {
                    let mapping = CreateFileMappingW(
                        file.as_raw_handle() as _,
                        std::ptr::null(),
                        PAGE_READONLY,
                        0,
                        0,
                        std::ptr::null(),
                    );
                    if !mapping.is_null() {
                        let ptr = MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, len as usize);
                        CloseHandle(mapping);
                        if !ptr.Value.is_null() {
                            // Keep the read-only view mapped for 'static; drop `file` safely.
                            let slice: &'static [u8] = std::slice::from_raw_parts(ptr.Value as *const u8, len as usize);
                            return Some(FontData::from_static(slice));
                        }
                    }
                }
            }
        }
    }
    std::fs::read(path).ok().map(FontData::from_owned)
}

pub fn install(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let mut front: Vec<String> = Vec::new();
    let mut back: Vec<String> = Vec::new();

    for file in ["segoeui.ttf", "arial.ttf", "tahoma.ttf"] {
        if let Some(fd) = load(file) {
            fonts.font_data.insert("segoe".into(), Arc::new(fd));
            front.push("segoe".into());
            break;
        }
    }
    // First CJK font found wins; all ship with Windows 10/11.
    for file in ["msjh.ttc", "msyh.ttc", "mingliub.ttc", "simsun.ttc", "YuGothR.ttc", "malgun.ttf"] {
        if let Some(fd) = load(file) {
            fonts.font_data.insert("cjk".into(), Arc::new(fd));
            back.push("cjk".into());
            break;
        }
    }
    if let Some(fd) = load("seguisym.ttf") {
        fonts.font_data.insert("symbols".into(), Arc::new(fd));
        back.push("symbols".into());
    }

    for family in [FontFamily::Proportional, FontFamily::Monospace] {
        let list = fonts.families.entry(family.clone()).or_default();
        if family == FontFamily::Proportional {
            for (i, f) in front.iter().enumerate() {
                list.insert(i, f.clone());
            }
        }
        list.extend(back.iter().cloned());
    }
    ctx.set_fonts(fonts);
}
