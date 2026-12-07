#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod fonts;
mod i18n;
mod icon;
mod pages;
mod sw_render;
mod task;
mod theme;
mod util;

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::sync::Arc;
use std::time::{Duration, Instant};
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::window::{Icon, Window, WindowId};

struct Host {
    window: Option<Arc<Window>>,
    egui_ctx: egui::Context,
    egui_state: Option<egui_winit::State>,
    app: Option<app::TdcApp>,
    renderer: sw_render::SwRenderer,
    repaint_at: Option<Instant>,
    proxy: EventLoopProxy<()>,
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
            proxy,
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
            .with_title("Turbo Disk Cleaner")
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
        self.app = Some(app::TdcApp::new(&self.egui_ctx));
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

        if matches!(event, WindowEvent::CloseRequested) {
            app.save_settings();
            event_loop.exit();
            return;
        }

        if matches!(event, WindowEvent::RedrawRequested) {
            let raw_input = state.take_egui_input(window);
            let full_output = self.egui_ctx.run(raw_input, |ctx| app.update(ctx));
            state.handle_platform_output(window, full_output.platform_output);

            if let Some(vp) = full_output.viewport_output.get(&egui::ViewportId::ROOT) {
                if vp.commands.iter().any(|c| matches!(c, egui::ViewportCommand::Close)) {
                    app.save_settings();
                    event_loop.exit();
                    return;
                }
                let delay = vp.repaint_delay;
                if delay.is_zero() {
                    self.repaint_at = None;
                    window.request_redraw();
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
            self.renderer.render(&primitives, size.width, size.height, ppp, theme::BG);
            if let Ok(h) = window.window_handle() {
                if let RawWindowHandle::Win32(w) = h.as_raw() {
                    self.renderer.present_gdi(w.hwnd.get() as _);
                }
            }
            return;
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
