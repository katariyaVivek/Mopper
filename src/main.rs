#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! Mopper — see what's using your disk, what removing it would do, and why.

mod a11y;
mod app;
mod clean;
mod elevated;
#[cfg(feature = "heap-stats")]
mod heapstats;
mod history;
mod knowledge;
mod leftovers;
mod model;
mod motion;
mod pace;
mod platform;
mod report;
mod rules;
mod scanner;
mod uninstall;
mod walk;

use std::sync::OnceLock;
use std::time::Instant;

/// When the process started; "time to first finding" is measured from here.
pub static STARTED: OnceLock<Instant> = OnceLock::new();
/// Set once the window exists, so the scanner can ask for repaints.
pub static UI_CTX: OnceLock<eframe::egui::Context> = OnceLock::new();

fn main() -> eframe::Result<()> {
    STARTED.get_or_init(Instant::now);
    platform::harden_process_search_paths();
    #[cfg(feature = "heap-stats")]
    heapstats::start_logger();
    let args: Vec<String> = std::env::args().collect();
    // The read-only helper Retry as administrator starts (src/elevated.rs):
    // it measures what it is asked over the pipe, answers and exits. No
    // window, no scan.
    if args.get(1).map(String::as_str) == Some("--measure-as-admin") {
        std::process::exit(elevated::helper_main(&args[2..]));
    }
    if args.get(1).map(String::as_str) == Some("--report") {
        let out = args
            .get(2)
            .cloned()
            .unwrap_or_else(|| "mopper-report.txt".into());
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
    let scan = scanner::start(app::repaint_window());
    let mut options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("Mopper")
            .with_inner_size([1180.0, 760.0])
            .with_min_inner_size([860.0, 560.0]),
        centered: true,
        ..Default::default()
    };
    choose_renderer(&mut options);
    eframe::run_native(
        "Mopper",
        options,
        Box::new(move |cc| Ok(Box::new(app::MopperApp::new(cc, scan)))),
    )
}

/// Memory experiment (docs/performance.md): `MOPPER_RENDERER=wgpu` draws with
/// wgpu instead of OpenGL; `WGPU_BACKEND=dx12|vulkan|gl` picks its API and
/// `MOPPER_ADAPTER=cpu` picks a software adapter (WARP on Windows).
/// Without the `wgpu` feature only OpenGL is built in.
#[cfg(not(feature = "wgpu"))]
fn choose_renderer(options: &mut eframe::NativeOptions) {
    options.renderer = eframe::Renderer::Glow;
}

#[cfg(feature = "wgpu")]
fn choose_renderer(options: &mut eframe::NativeOptions) {
    use eframe::egui_wgpu::{wgpu, WgpuSetup, WgpuSetupCreateNew};
    if !std::env::var("MOPPER_RENDERER").is_ok_and(|v| v.eq_ignore_ascii_case("wgpu")) {
        options.renderer = eframe::Renderer::Glow;
        return;
    }
    options.renderer = eframe::Renderer::Wgpu;
    if std::env::var("MOPPER_ADAPTER").is_ok_and(|v| v.eq_ignore_ascii_case("cpu")) {
        let mut setup = WgpuSetupCreateNew::without_display_handle();
        setup.native_adapter_selector =
            Some(std::sync::Arc::new(|adapters: &[wgpu::Adapter], _| {
                adapters
                    .iter()
                    .find(|a| a.get_info().device_type == wgpu::DeviceType::Cpu)
                    .cloned()
                    .ok_or_else(|| "no software adapter".to_string())
            }));
        options.wgpu_options.wgpu_setup = WgpuSetup::CreateNew(setup);
    }
}
