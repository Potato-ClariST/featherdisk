#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod fonts;
mod i18n;
mod icon;
mod pages;
mod task;
mod theme;
mod util;

use eframe::egui;
use std::sync::Arc;

const APP_ID: &str = "TurboDiskCleaner";

fn options(renderer: eframe::Renderer) -> eframe::NativeOptions {
    let icon = egui::IconData { rgba: icon::render(64), width: 64, height: 64 };
    eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Turbo Disk Cleaner")
            .with_app_id(APP_ID)
            .with_inner_size([1120.0, 740.0])
            .with_min_inner_size([880.0, 560.0])
            .with_icon(Arc::new(icon)),
        renderer,
        ..Default::default()
    }
}

fn main() {
    // Prefer the integrated GPU: this is a utility, not a game.
    std::env::set_var("WGPU_POWER_PREF", "low");
    // wgpu tries DX12, then Vulkan, then GL, and works with the software
    // adapter on machines without GPU drivers. OpenGL is the fallback.
    // TDC_RENDERER=glow swaps the order (for troubleshooting).
    let mut order = [eframe::Renderer::Wgpu, eframe::Renderer::Glow];
    if std::env::var("TDC_RENDERER").is_ok_and(|v| v.eq_ignore_ascii_case("glow")) {
        order.reverse();
    }
    for renderer in order {
        let r = eframe::run_native(APP_ID, options(renderer), Box::new(|cc| Ok(Box::new(app::TdcApp::new(cc)))));
        if r.is_ok() {
            break;
        }
    }
}
