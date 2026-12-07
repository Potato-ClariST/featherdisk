//! Background work with progress the GUI can poll every frame.

use eframe::egui;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use tdc_core::Progress;

pub struct Task<T> {
    pub progress: Progress,
    handle: Option<JoinHandle<T>>,
    started: Instant,
}

impl<T: Send + 'static> Task<T> {
    pub fn spawn(ctx: &egui::Context, f: impl FnOnce(&Progress) -> T + Send + 'static) -> Self {
        let progress = Progress::new();
        let p = progress.clone();
        let ctx = ctx.clone();
        let handle = thread::Builder::new()
            .name("worker".into())
            // Deep folder trees recurse; give them room.
            .stack_size(64 << 20)
            .spawn(move || {
                let r = f(&p);
                ctx.request_repaint();
                r
            })
            .expect("spawn worker");
        Task { progress, handle: Some(handle), started: Instant::now() }
    }

    /// Some(result) once the worker has finished; Err when it panicked.
    pub fn poll(&mut self) -> Option<thread::Result<T>> {
        if self.handle.as_ref().is_some_and(|h| h.is_finished()) {
            self.handle.take().map(|h| h.join())
        } else {
            None
        }
    }

    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }
}
