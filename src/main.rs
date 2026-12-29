#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! Mopper — see what's using your disk, what removing it would do, and why.

mod a11y;
mod app;
mod clean;
mod elevated;
mod errors;
mod export;
#[cfg(feature = "heap-stats")]
mod heapstats;
mod history;
mod knowledge;
mod leftovers;
mod model;
mod motion;
mod pace;
mod planner;
mod platform;
mod preview;
mod report;
mod rules;
mod scanner;
mod treemap;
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
    if is_version_flag(&args) {
        platform::attach_parent_console();
        println!("{}", version_string());
        return Ok(());
    }
    // The read-only helper Retry as administrator starts (src/elevated.rs):
    // it measures what it is asked over the pipe, answers and exits. No
    // window, no scan.
    if args.get(1).map(String::as_str) == Some("--measure-as-admin") {
        std::process::exit(elevated::helper_main(&args[2..]));
    }
    if let Some(parsed) = parse_report_args(&args) {
        platform::attach_parent_console();
        let report_args = match parsed {
            Ok(a) => a,
            Err(msg) => {
                eprintln!("{msg}");
                std::process::exit(1);
            }
        };
        if let Err(e) = report::run(&report_args.out_path, report_args.include_paths) {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                eprintln!(
                    "{} already exists. Mopper never replaces a file; choose a new name.",
                    report_args.out_path
                );
            } else {
                eprintln!("Could not write {}: {e}", report_args.out_path);
            }
            std::process::exit(1);
        }
        return Ok(());
    }
    // Start scanning before the window is even created: the first findings
    // are often ready by the time the first frame is drawn (decision 6A).
    let scan = scanner::start(app::repaint_window());
    let mut viewport = eframe::egui::ViewportBuilder::default()
        .with_title("Mopper")
        .with_inner_size([1180.0, 760.0])
        .with_min_inner_size([860.0, 560.0]);
    if let Some(icon) = load_app_icon() {
        viewport = viewport.with_icon(icon);
    }
    let mut options = eframe::NativeOptions {
        viewport,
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

const APP_ICON_ICO: &[u8] = include_bytes!("../packaging/mopper.ico");

#[derive(Debug, PartialEq, Eq)]
struct ReportArgs {
    out_path: String,
    include_paths: bool,
}

fn parse_report_args(args: &[String]) -> Option<Result<ReportArgs, String>> {
    let rest = match (
        args.get(1).map(String::as_str),
        args.get(2).map(String::as_str),
    ) {
        (Some("--report"), _) => &args[2..],
        (Some("--include-paths"), Some("--report")) => &args[3..],
        _ => return None,
    };
    let mut include_paths = args.get(1).map(String::as_str) == Some("--include-paths");
    let mut out_path: Option<String> = None;
    for arg in rest {
        if arg == "--include-paths" {
            include_paths = true;
        } else if arg.starts_with('-') {
            return Some(Err(format!("Unknown option for --report: {arg}")));
        } else if out_path.is_none() {
            out_path = Some(arg.clone());
        } else {
            return Some(Err(format!(
                "Unexpected extra argument for --report: {arg}"
            )));
        }
    }
    Some(Ok(ReportArgs {
        out_path: out_path.unwrap_or_else(|| "mopper-report.txt".into()),
        include_paths,
    }))
}

fn is_version_flag(args: &[String]) -> bool {
    matches!(args.get(1).map(String::as_str), Some("--version" | "-V"))
}

fn version_string() -> String {
    format!("mopper {}", env!("CARGO_PKG_VERSION"))
}

fn load_app_icon() -> Option<eframe::egui::IconData> {
    decode_ico_dib(APP_ICON_ICO)
}

/// Decodes the largest uncompressed 32-bit BGRA DIB entry from a Windows `.ico`
/// file into `eframe::egui::IconData` without pulling in an image-decoding crate.
fn decode_ico_dib(bytes: &[u8]) -> Option<eframe::egui::IconData> {
    if bytes.len() < 6 {
        return None;
    }
    let reserved = u16::from_le_bytes([bytes[0], bytes[1]]);
    let ico_type = u16::from_le_bytes([bytes[2], bytes[3]]);
    let count = usize::from(u16::from_le_bytes([bytes[4], bytes[5]]));
    if reserved != 0 || ico_type != 1 || count == 0 {
        return None;
    }
    let dir_end = 6usize.checked_add(count.checked_mul(16)?)?;
    if bytes.len() < dir_end {
        return None;
    }

    let mut best: Option<(u32, u32, usize, usize)> = None;
    for i in 0..count {
        let entry = &bytes[6 + i * 16..6 + (i + 1) * 16];
        let w = if entry[0] == 0 {
            256
        } else {
            u32::from(entry[0])
        };
        let h = if entry[1] == 0 {
            256
        } else {
            u32::from(entry[1])
        };
        let size = usize::try_from(u32::from_le_bytes([
            entry[8], entry[9], entry[10], entry[11],
        ]))
        .ok()?;
        let offset = usize::try_from(u32::from_le_bytes([
            entry[12], entry[13], entry[14], entry[15],
        ]))
        .ok()?;
        let end = offset.checked_add(size)?;
        if end > bytes.len() || size < 40 {
            continue;
        }
        let payload = &bytes[offset..end];
        // Skip PNG-compressed entries (e.g. 256x256); decode 32-bit BI_RGB DIBs.
        if payload.starts_with(b"\x89PNG\r\n\x1a\n") {
            continue;
        }
        let header_size = usize::try_from(u32::from_le_bytes([
            payload[0], payload[1], payload[2], payload[3],
        ]))
        .ok()?;
        let bit_count = u16::from_le_bytes([payload[14], payload[15]]);
        let compression = u32::from_le_bytes([payload[16], payload[17], payload[18], payload[19]]);
        if header_size < 40 || bit_count != 32 || compression != 0 {
            continue;
        }
        let pixel_bytes = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
        if header_size.checked_add(pixel_bytes)? > payload.len() {
            continue;
        }
        if best.is_none_or(|(bw, bh, _, _)| w * h > bw * bh) {
            best = Some((w, h, offset + header_size, pixel_bytes));
        }
    }

    let (width, height, pixel_offset, pixel_bytes) = best?;
    let src = &bytes[pixel_offset..pixel_offset + pixel_bytes];
    let row_bytes = (width as usize) * 4;
    let mut rgba = Vec::with_capacity(pixel_bytes);
    // DIB pixel rows are stored bottom-up in BGRA order.
    for y in (0..height as usize).rev() {
        let row = &src[y * row_bytes..(y + 1) * row_bytes];
        for px in row.as_chunks::<4>().0 {
            rgba.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
        }
    }
    Some(eframe::egui::IconData {
        rgba,
        width,
        height,
    })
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

#[cfg(test)]
mod tests {
    use super::{
        decode_ico_dib, is_version_flag, load_app_icon, parse_report_args, version_string,
        ReportArgs,
    };

    #[test]
    fn report_args_parses_default_and_include_paths() {
        let s = |xs: &[&str]| xs.iter().map(|v| (*v).to_string()).collect::<Vec<_>>();
        assert_eq!(parse_report_args(&s(&["mopper"])), None);
        assert_eq!(parse_report_args(&s(&["mopper", "--version"])), None);
        assert_eq!(
            parse_report_args(&s(&["mopper", "--report"])),
            Some(Ok(ReportArgs {
                out_path: "mopper-report.txt".into(),
                include_paths: false,
            }))
        );
        assert_eq!(
            parse_report_args(&s(&["mopper", "--report", "out.txt"])),
            Some(Ok(ReportArgs {
                out_path: "out.txt".into(),
                include_paths: false,
            }))
        );
        assert_eq!(
            parse_report_args(&s(&["mopper", "--report", "out.txt", "--include-paths"])),
            Some(Ok(ReportArgs {
                out_path: "out.txt".into(),
                include_paths: true,
            }))
        );
        assert_eq!(
            parse_report_args(&s(&["mopper", "--report", "--include-paths", "out.txt"])),
            Some(Ok(ReportArgs {
                out_path: "out.txt".into(),
                include_paths: true,
            }))
        );
        assert_eq!(
            parse_report_args(&s(&["mopper", "--report", "--include-paths"])),
            Some(Ok(ReportArgs {
                out_path: "mopper-report.txt".into(),
                include_paths: true,
            }))
        );
        assert_eq!(
            parse_report_args(&s(&["mopper", "--include-paths", "--report", "out.txt"])),
            Some(Ok(ReportArgs {
                out_path: "out.txt".into(),
                include_paths: true,
            }))
        );
        assert!(matches!(
            parse_report_args(&s(&["mopper", "--report", "out.txt", "--unknown"])),
            Some(Err(_))
        ));
        assert!(matches!(
            parse_report_args(&s(&["mopper", "--report", "a.txt", "b.txt"])),
            Some(Err(_))
        ));
    }

    #[test]
    fn version_flag_recognizes_long_and_short_forms() {
        assert!(is_version_flag(&["mopper".into(), "--version".into()]));
        assert!(is_version_flag(&["mopper".into(), "-V".into()]));
        assert!(!is_version_flag(&["mopper".into()]));
        assert!(!is_version_flag(&["mopper".into(), "-v".into()]));
        assert!(!is_version_flag(&["mopper".into(), "--report".into()]));
        assert!(!is_version_flag(&[
            "mopper".into(),
            "--measure-as-admin".into()
        ]));
    }

    #[test]
    fn version_string_matches_package_version() {
        assert_eq!(
            version_string(),
            format!("mopper {}", env!("CARGO_PKG_VERSION"))
        );
    }

    #[test]
    fn app_icon_decodes_to_expected_dimensions_and_rgba() {
        let icon = load_app_icon().expect("embedded packaging/mopper.ico should decode");
        assert_eq!(icon.width, 48);
        assert_eq!(icon.height, 48);
        assert_eq!(icon.rgba.len(), (icon.width * icon.height * 4) as usize);
        assert!(
            icon.rgba.as_chunks::<4>().0.iter().any(|px| px[3] > 0),
            "decoded icon should contain visible non-transparent pixels"
        );
    }

    #[test]
    fn decode_ico_dib_rejects_invalid_bytes() {
        assert!(decode_ico_dib(&[]).is_none());
        assert!(decode_ico_dib(b"not an ico").is_none());
    }
}
