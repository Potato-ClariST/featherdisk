//! Compare the MFT reader with the directory walker on one drive.
//! Run elevated: `cargo run --release -p featherdisk-core --example bench -- C`

use std::path::PathBuf;
use featherdisk_core::{mft, walker, Progress};

fn gb(b: u64) -> f64 {
    b as f64 / (1u64 << 30) as f64
}

fn main() {
    let letter = std::env::args().nth(1).and_then(|a| a.chars().next()).unwrap_or('C');
    let used = featherdisk_core::drives::info(letter).map(|d| d.used()).unwrap_or(0);
    println!("{letter}: used by Windows: {:.1} GB", gb(used));

    match mft::scan_volume(letter, &Progress::new()) {
        Ok(r) => println!(
            "MFT    : {:>6.2}s  {:.1} GB  {} files  {} dirs  ({:.1} MB tree)",
            r.elapsed.as_secs_f64(),
            gb(r.total_size()),
            r.total_files(),
            r.total_dirs,
            r.tree.mem_bytes() as f64 / (1024.0 * 1024.0)
        ),
        Err(e) => println!("MFT    : failed: {e}"),
    }
    let r = walker::scan(&PathBuf::from(format!("{letter}:\\")), &Progress::new());
    println!(
        "Walker : {:>6.2}s  {:.1} GB  {} files  {} dirs  ({} unreadable, {:.1} MB tree)",
        r.elapsed.as_secs_f64(),
        gb(r.total_size()),
        r.total_files(),
        r.total_dirs,
        r.errors,
        r.tree.mem_bytes() as f64 / (1024.0 * 1024.0)
    );
}
