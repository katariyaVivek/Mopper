#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! Mopper — see what's using your disk, what removing it would do, and why.

mod app;
mod knowledge;
mod leftovers;
mod model;
mod pace;
mod platform;
mod report;
mod rules;
mod scanner;
mod walk;

use std::sync::OnceLock;
use std::time::Instant;

/// When the process started; "time to first finding" is measured from here.
pub static STARTED: OnceLock<Instant> = OnceLock::new();
/// Set once the window exists, so the scanner can ask for repaints.
pub static UI_CTX: OnceLock<eframe::egui::Context> = OnceLock::new();

fn main() -> eframe::Result<()> {
    STARTED.get_or_init(Instant::now);
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--report") {
        let out = args.get(2).cloned().unwrap_or_else(|| "mopper-report.txt".into());
        if let Err(e) = report::run(&out) {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                eprintln!("{out} already exists. Mopper never replaces a file; choose a new name.");
            } else {
                eprintln!("Could not write {out}: {e}");
            }
            std::process::exit(1);
        }
        return Ok(());
    }
    // Start scanning before the window is even created: the first findings
    // are often ready by the time the first frame is drawn (decision 6A).
    let scan = scanner::start(std::sync::Arc::new(|| {
        if let Some(ctx) = UI_CTX.get() {
            ctx.request_repaint();
        }
    }));
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("Mopper")
            .with_inner_size([1180.0, 760.0])
            .with_min_inner_size([860.0, 560.0]),
        centered: true,
        ..Default::default()
    };
    eframe::run_native("Mopper", options, Box::new(move |cc| Ok(Box::new(app::MopperApp::new(cc, scan)))))
}
