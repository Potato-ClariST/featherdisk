#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod fonts;
mod i18n;
mod icon;
mod pages;
use featherdisk_sw_render as sw_render;
mod task;
mod theme;
mod util;

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{GlobalFree, HANDLE};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
};
use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::Key;
use winit::window::{Icon, Window, WindowId};

const CF_UNICODETEXT: u32 = 13;

fn clipboard_get_text() -> Option<String> {
    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return None;
        }
        let handle = GetClipboardData(CF_UNICODETEXT);
        let text = if !handle.is_null() {
            let ptr = GlobalLock(handle as _) as *const u16;
            if !ptr.is_null() {
                let mut len = 0usize;
                while *ptr.add(len) != 0 {
                    len += 1;
                }
                let s = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len));
                GlobalUnlock(handle as _);
                Some(s)
            } else {
                None
            }
        } else {
            None
        };
        CloseClipboard();
        text
    }
}

fn clipboard_set_text(text: &str) {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = wide.len() * 2;
    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return;
        }
        EmptyClipboard();
        let hmem = GlobalAlloc(GMEM_MOVEABLE, bytes);
        if !hmem.is_null() {
            let dst = GlobalLock(hmem) as *mut u16;
            if !dst.is_null() {
                std::ptr::copy_nonoverlapping(wide.as_ptr(), dst, wide.len());
                GlobalUnlock(hmem);
                if SetClipboardData(CF_UNICODETEXT, hmem as HANDLE).is_null() {
                    GlobalFree(hmem);
                }
            } else {
                GlobalFree(hmem);
            }
        }
        CloseClipboard();
    }
}

struct Host {
    window: Option<Arc<Window>>,
    egui_ctx: egui::Context,
    egui_state: Option<egui_winit::State>,
    app: Option<app::FeatherDiskApp>,
    renderer: sw_render::SwRenderer,
    repaint_at: Option<Instant>,
    last_frame: Instant,
    proxy: EventLoopProxy<()>,
    ctrl: bool,
    pending_events: Vec<egui::Event>,
}

impl Host {
    fn new(proxy: EventLoopProxy<()>) -> Self {
        Self {
            window: None,
            egui_ctx: egui::Context::default(),
            egui_state: None,
            app: None,
            renderer: sw_render::SwRenderer::default(),
            repaint_at: None,
            last_frame: Instant::now(),
            proxy,
            ctrl: false,
            pending_events: Vec::new(),
        }
    }
}

impl ApplicationHandler<()> for Host {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let win_icon = Icon::from_rgba(icon::render(64), 64, 64).ok();
        let attrs = Window::default_attributes()
            .with_title("FeatherDisk")
            .with_inner_size(LogicalSize::new(1120.0, 740.0))
            .with_min_inner_size(LogicalSize::new(880.0, 560.0))
            .with_window_icon(win_icon);
        let window = Arc::new(event_loop.create_window(attrs).expect("create window"));

        let proxy = self.proxy.clone();
        self.egui_ctx.set_request_repaint_callback(move |_info| {
            let _ = proxy.send_event(());
        });

        let state = egui_winit::State::new(
            self.egui_ctx.clone(),
            egui::ViewportId::ROOT,
            &window,
            Some(window.scale_factor() as f32),
            None,
            None,
        );
        self.app = Some(app::FeatherDiskApp::new(&self.egui_ctx));
        self.egui_state = Some(state);
        window.request_redraw();
        self.window = Some(window);
    }

    fn user_event(&mut self, _event_loop: &ActiveEventLoop, _event: ()) {
        if let Some(w) = &self.window {
            w.request_redraw();
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _window_id: WindowId, event: WindowEvent) {
        let (Some(window), Some(state), Some(app)) = (&self.window, &mut self.egui_state, &mut self.app) else {
            return;
        };

        match &event {
            WindowEvent::CloseRequested => {
                app.save_settings();
                event_loop.exit();
                return;
            }
            WindowEvent::ModifiersChanged(m) => {
                self.ctrl = m.state().control_key();
            }
            WindowEvent::KeyboardInput { event: ke, .. }
                if self.ctrl && ke.state.is_pressed() =>
            {
                if let Key::Character(s) = &ke.logical_key {
                    if s.eq_ignore_ascii_case("v") {
                        if let Some(text) = clipboard_get_text() {
                            self.pending_events.push(egui::Event::Paste(text));
                            window.request_redraw();
                        }
                    }
                }
            }
            WindowEvent::RedrawRequested => {
                let frame_start = Instant::now();
                self.last_frame = frame_start;
                let mut raw_input = state.take_egui_input(window);
                if !self.pending_events.is_empty() {
                    raw_input.events.append(&mut self.pending_events);
                }
                let full_output = self.egui_ctx.run(raw_input, |ctx| app.update(ctx));
                for cmd in &full_output.platform_output.commands {
                    if let egui::OutputCommand::CopyText(text) = cmd {
                        clipboard_set_text(text);
                    }
                }
                state.handle_platform_output(window, full_output.platform_output);

                if let Some(vp) = full_output.viewport_output.get(&egui::ViewportId::ROOT) {
                    if vp.commands.iter().any(|c| matches!(c, egui::ViewportCommand::Close)) {
                        app.save_settings();
                        event_loop.exit();
                        return;
                    }
                    let delay = vp.repaint_delay;
                    if delay.is_zero() {
                        // Pace continuous repaints (e.g. scroll deceleration) to 120 Hz
                        // so Win32 mouse/wheel messages drain before the next frame.
                        self.repaint_at = Some(self.last_frame + Duration::from_millis(8));
                    } else if delay < Duration::from_secs(3600) {
                        self.repaint_at = Some(Instant::now() + delay);
                    } else {
                        self.repaint_at = None;
                    }
                }

                self.renderer.apply_textures(&full_output.textures_delta);
                let ppp = self.egui_ctx.pixels_per_point();
                let primitives = self.egui_ctx.tessellate(full_output.shapes, ppp);
                let size = window.inner_size();
                if let Ok(h) = window.window_handle() {
                    if let RawWindowHandle::Win32(w) = h.as_raw() {
                        self.renderer.render_and_present(
                            w.hwnd.get() as _,
                            &primitives,
                            size.width,
                            size.height,
                            ppp,
                            theme::BG,
                        );
                    }
                }
                return;
            }
            _ => {}
        }

        let resp = state.on_window_event(window, &event);
        if resp.repaint || matches!(event, WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. }) {
            window.request_redraw();
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if let Some(at) = self.repaint_at {
            let now = Instant::now();
            if now >= at {
                self.repaint_at = None;
                if let Some(w) = &self.window {
                    w.request_redraw();
                }
            } else {
                event_loop.set_control_flow(ControlFlow::WaitUntil(at));
                return;
            }
        }
        event_loop.set_control_flow(ControlFlow::Wait);
    }
}

fn main() {
    let event_loop = EventLoop::<()>::with_user_event().build().expect("event loop");
    let mut host = Host::new(event_loop.create_proxy());
    let _ = event_loop.run_app(&mut host);
}
