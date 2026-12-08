//! Read-only check of program listing and remnant detection on this PC.
//! `cargo run --release -p featherdisk-core --example programs [name filter]`
//! Nothing is uninstalled or deleted.

use featherdisk_core::{orphans, programs, uninstall, Progress};

fn main() {
    let filter = std::env::args().nth(1).unwrap_or_default().to_lowercase();
    let t = std::time::Instant::now();
    let all = programs::list_all();
    let store = all.iter().filter(|p| p.is_store()).count();
    println!("{} programs ({} Store) in {:.2}s", all.len(), store, t.elapsed().as_secs_f64());
    if filter == "--store" {
        for p in all.iter().filter(|p| p.is_store()) {
            println!("   {}{} | {}", if p.builtin { "[builtin] " } else { "" }, p.name, p.publisher);
        }
        return;
    }
    for p in all.iter().filter(|p| !filter.is_empty() && p.name.to_lowercase().contains(&filter)) {
        println!("\n== {} | {} | {}", p.name, p.publisher, p.version);
        println!("   location: {:?} (guessed: {})", p.install_location, p.location_guessed);
        println!("   plan quiet: {:?}", uninstall::plan(p, true));
        for r in uninstall::find_remnants(p, &all) {
            println!("   [{}] {:>10}  {}", if r.sure { "x" } else { " " }, r.size, r.label());
        }
    }
    let t = std::time::Instant::now();
    let o = orphans::scan_folders(&all, &Progress::new());
    println!("\n{} orphan folders in {:.2}s:", o.len(), t.elapsed().as_secs_f64());
    for x in o.iter().take(25) {
        println!("   {:>12}  {}", x.size, x.path.display());
    }
}
