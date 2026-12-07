//! Core logic for Turbo Disk Cleaner. Everything that touches the disk lives
//! here so it can be unit tested without the GUI.

pub mod admin;
pub mod browser;
pub mod delete;
pub mod drives;
pub mod dupes;
pub mod junk;
pub mod leftovers;
pub mod mft;
pub mod orphans;
pub mod procs;
pub mod programs;
pub mod reg;
pub mod uninstall;
pub mod progress;
pub mod recycle;
pub mod rules;
pub mod safety;
pub mod scan;
pub mod walker;
mod win;

pub use progress::Progress;
