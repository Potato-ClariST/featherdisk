//! Use Windows' own fonts: Segoe UI for Latin text and Microsoft JhengHei for
//! Chinese, so Traditional Chinese renders without bundling a 20 MB font.

use eframe::egui::{self, FontData, FontDefinitions, FontFamily};
use std::path::PathBuf;
use std::sync::Arc;

fn font_dir() -> PathBuf {
    std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows")).join("Fonts")
}

fn load(name: &str) -> Option<FontData> {
    std::fs::read(font_dir().join(name)).ok().map(FontData::from_owned)
}

pub fn install(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let mut front: Vec<String> = Vec::new();
    let mut back: Vec<String> = Vec::new();

    if let Some(fd) = load("segoeui.ttf") {
        fonts.font_data.insert("segoe".into(), Arc::new(fd));
        front.push("segoe".into());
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
