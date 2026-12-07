//! Lock-free progress reporting shared between a worker thread and the GUI.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

#[derive(Clone, Default)]
pub struct Progress(Arc<Inner>);

#[derive(Default)]
struct Inner {
    cancel: AtomicBool,
    phase: AtomicU32,
    items: AtomicU64,
    bytes: AtomicU64,
    done: AtomicU64,
    total: AtomicU64,
    message: Mutex<String>,
}

impl Progress {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn cancel(&self) {
        self.0.cancel.store(true, Relaxed);
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.cancel.load(Relaxed)
    }
    pub fn set_phase(&self, phase: u32) {
        self.0.phase.store(phase, Relaxed);
        self.0.done.store(0, Relaxed);
        self.0.total.store(0, Relaxed);
    }
    pub fn phase(&self) -> u32 {
        self.0.phase.load(Relaxed)
    }
    pub fn add_items(&self, n: u64) {
        self.0.items.fetch_add(n, Relaxed);
    }
    pub fn items(&self) -> u64 {
        self.0.items.load(Relaxed)
    }
    pub fn add_bytes(&self, n: u64) {
        self.0.bytes.fetch_add(n, Relaxed);
    }
    pub fn bytes(&self) -> u64 {
        self.0.bytes.load(Relaxed)
    }
    pub fn set_total(&self, n: u64) {
        self.0.total.store(n, Relaxed);
    }
    pub fn inc_done(&self, n: u64) {
        self.0.done.fetch_add(n, Relaxed);
    }
    /// Fraction complete, when the total is known.
    pub fn fraction(&self) -> Option<f32> {
        let total = self.0.total.load(Relaxed);
        (total > 0).then(|| (self.0.done.load(Relaxed) as f64 / total as f64).min(1.0) as f32)
    }
    pub fn set_message(&self, msg: impl Into<String>) {
        if let Ok(mut m) = self.0.message.try_lock() {
            *m = msg.into();
        }
    }
    pub fn message(&self) -> String {
        self.0.message.lock().map(|m| m.clone()).unwrap_or_default()
    }
}
