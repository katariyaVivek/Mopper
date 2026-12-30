#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! Mopper — see what's using your disk, what removing it would do, and why.

mod a11y;
mod app;
mod clean;
mod duplicates;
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

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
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
    let args: Vec<OsString> = std::env::args_os().collect();
    if is_version_flag(&args) {
        platform::attach_parent_console();
        println!("{}", version_string());
        return Ok(());
    }
    // The read-only helper Retry as administrator starts (src/elevated.rs):
    // it measures what it is asked over the pipe, answers and exits. No
    // window, no scan.
    if is_measure_as_admin(&args) {
        let helper_args: Vec<String> = args[2..]
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        std::process::exit(elevated::helper_main(&helper_args));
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
    let initial_inspect = parse_launch_path(&args, std::env::current_dir().ok().as_deref());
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
        Box::new(move |cc| Ok(Box::new(app::MopperApp::new(cc, scan, initial_inspect)))),
    )
}

const APP_ICON_ICO: &[u8] = include_bytes!("../packaging/mopper.ico");

#[derive(Debug, PartialEq, Eq)]
struct ReportArgs {
    out_path: String,
    include_paths: bool,
}

fn parse_report_args<S: AsRef<OsStr>>(args: &[S]) -> Option<Result<ReportArgs, String>> {
    let first = args.get(1).and_then(|a| a.as_ref().to_str());
    let second = args.get(2).and_then(|a| a.as_ref().to_str());
    let rest = match (first, second) {
        (Some("--report"), _) => &args[2..],
        (Some("--include-paths"), Some("--report")) => &args[3..],
        _ => return None,
    };
    let mut include_paths = first == Some("--include-paths");
    let mut out_path: Option<String> = None;
    for raw in rest {
        let Some(arg) = raw.as_ref().to_str() else {
            return Some(Err(format!(
                "Invalid UTF-8 argument for --report: {}",
                raw.as_ref().to_string_lossy()
            )));
        };
        if arg == "--include-paths" {
            include_paths = true;
        } else if arg.starts_with('-') {
            return Some(Err(format!("Unknown option for --report: {arg}")));
        } else if out_path.is_none() {
            out_path = Some(arg.to_string());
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

fn is_version_flag(args: &[OsString]) -> bool {
    matches!(
        args.get(1).and_then(|a| a.to_str()),
        Some("--version" | "-V")
    )
}

fn is_measure_as_admin(args: &[OsString]) -> bool {
    args.get(1).and_then(|a| a.to_str()) == Some("--measure-as-admin")
}

/// Extract and normalize the first positional folder/drive launch path without
/// touching the filesystem or following links. Existing flag modes and unknown
/// `-` arguments are never treated as paths; extra positional items are ignored.
fn parse_launch_path(args: &[OsString], cwd: Option<&Path>) -> Option<PathBuf> {
    if is_version_flag(args) || is_measure_as_admin(args) || parse_report_args(args).is_some() {
        return None;
    }
    let raw = args.iter().skip(1).find_map(|os| {
        if os.is_empty() || os.as_encoded_bytes().starts_with(b"-") {
            return None;
        }
        // Windows argv parses `"C:\Users\"` as `C:\Users"` and `"D:\"` as `D:"`.
        // Strip matching/trailing ASCII quotes on valid UTF-8 strings without
        // touching non-UTF-8 OS paths.
        if let Some(s) = os.to_str() {
            let trimmed = s.trim_matches('"');
            if trimmed.is_empty() {
                return None;
            }
            Some(OsString::from(trimmed))
        } else {
            Some(os.clone())
        }
    })?;

    let resolved = resolve_launch_path(&raw, cwd);
    Some(platform::normalize_inspect_path(&resolved))
}

fn resolve_launch_path(raw: &OsStr, cwd: Option<&Path>) -> PathBuf {
    if let Some(s) = raw.to_str() {
        let bytes = s.as_bytes();
        // Bare drive such as `D:` -> normalize_inspect_path turns it into `D:\`.
        if bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            return PathBuf::from(s);
        }
        // Windows drive-rooted (`C:\...`, `C:/...`) or UNC/extended (`\\...`).
        let is_win_rooted = (bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && (bytes[2] == b'\\' || bytes[2] == b'/'))
            || s.starts_with(r"\\");
        if is_win_rooted {
            return PathBuf::from(s);
        }
        if s == "." {
            return cwd.map_or_else(|| PathBuf::from(s), Path::to_path_buf);
        }
        let mut stripped = s;
        while let Some(rest) = stripped
            .strip_prefix("./")
            .or_else(|| stripped.strip_prefix(r".\"))
        {
            stripped = rest;
        }
        if stripped.is_empty() {
            return cwd.map_or_else(|| PathBuf::from(s), Path::to_path_buf);
        }
        let p = Path::new(stripped);
        if p.is_absolute() {
            return p.to_path_buf();
        }
        return match cwd {
            Some(dir) => dir.join(p),
            None => p.to_path_buf(),
        };
    }

    let p = Path::new(raw);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        match cwd {
            Some(dir) => dir.join(p),
            None => p.to_path_buf(),
        }
    }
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

    mod launch_path_tests {
        use super::super::{
            is_measure_as_admin, is_version_flag, parse_launch_path, parse_report_args,
        };
        use std::ffi::OsString;
        use std::path::{Path, PathBuf};

        fn os(xs: &[&str]) -> Vec<OsString> {
            xs.iter().map(OsString::from).collect()
        }

        #[test]
        fn existing_flags_never_produce_launch_path() {
            let cwd = Path::new("/work");
            assert_eq!(parse_launch_path(&os(&["mopper"]), Some(cwd)), None);
            assert_eq!(
                parse_launch_path(&os(&["mopper", "--version"]), Some(cwd)),
                None
            );
            assert_eq!(parse_launch_path(&os(&["mopper", "-V"]), Some(cwd)), None);
            assert_eq!(
                parse_launch_path(
                    &os(&["mopper", "--measure-as-admin", "pipe-1", "42"]),
                    Some(cwd)
                ),
                None
            );
            assert!(is_measure_as_admin(&os(&[
                "mopper",
                "--measure-as-admin",
                "pipe-1",
                "42"
            ])));
            assert!(is_version_flag(&os(&["mopper", "--version"])));
            assert!(is_version_flag(&os(&["mopper", "-V"])));
            assert_eq!(
                parse_launch_path(&os(&["mopper", "--report"]), Some(cwd)),
                None
            );
            assert_eq!(
                parse_launch_path(&os(&["mopper", "--report", "out.txt"]), Some(cwd)),
                None
            );
            assert_eq!(
                parse_launch_path(
                    &os(&["mopper", "--report", "--include-paths", "out.txt"]),
                    Some(cwd)
                ),
                None
            );
            assert_eq!(
                parse_launch_path(
                    &os(&["mopper", "--include-paths", "--report", "out.txt"]),
                    Some(cwd)
                ),
                None
            );
            assert_eq!(
                parse_launch_path(&os(&["mopper", "--include-paths"]), Some(cwd)),
                None
            );
            assert!(parse_report_args(&os(&["mopper", "--report", "out.txt"])).is_some());
        }

        #[test]
        fn unknown_flags_and_empty_args_are_ignored() {
            let cwd = Path::new("/work");
            assert_eq!(
                parse_launch_path(&os(&["mopper", "--unknown"]), Some(cwd)),
                None
            );
            assert_eq!(parse_launch_path(&os(&["mopper", "-x"]), Some(cwd)), None);
            assert_eq!(parse_launch_path(&os(&["mopper", ""]), Some(cwd)), None);
            assert_eq!(parse_launch_path(&os(&["mopper", "\"\""]), Some(cwd)), None);
            assert_eq!(
                parse_launch_path(&os(&["mopper", "--unknown", r"C:\Users"]), Some(cwd)),
                Some(PathBuf::from(r"C:\Users"))
            );
        }

        #[test]
        fn drive_roots_and_trailing_backslashes_normalize() {
            let cwd = Path::new("/work");
            assert_eq!(
                parse_launch_path(&os(&["mopper", "D:"]), Some(cwd)),
                Some(PathBuf::from(r"D:\"))
            );
            assert_eq!(
                parse_launch_path(&os(&["mopper", r"D:\"]), Some(cwd)),
                Some(PathBuf::from(r"D:\"))
            );
            assert_eq!(
                parse_launch_path(&os(&["mopper", "D:/"]), Some(cwd)),
                Some(PathBuf::from(r"D:\"))
            );
            // Windows argv turns `"D:\"` into `D:"` and `"C:\Users\"` into `C:\Users"`.
            assert_eq!(
                parse_launch_path(&os(&["mopper", r#"D:""#]), Some(cwd)),
                Some(PathBuf::from(r"D:\"))
            );
            assert_eq!(
                parse_launch_path(&os(&["mopper", r#"C:\Users""#]), Some(cwd)),
                Some(PathBuf::from(r"C:\Users"))
            );
            assert_eq!(
                parse_launch_path(&os(&["mopper", r#""C:\Users\""#]), Some(cwd)),
                Some(PathBuf::from(r"C:\Users"))
            );
            assert_eq!(
                parse_launch_path(&os(&["mopper", r"C:\Users\"]), Some(cwd)),
                Some(PathBuf::from(r"C:\Users"))
            );
            assert_eq!(
                parse_launch_path(&os(&["mopper", r"C:\Users\\"]), Some(cwd)),
                Some(PathBuf::from(r"C:\Users"))
            );
            assert_eq!(
                parse_launch_path(&os(&["mopper", r"\\?\C:\Users\"]), Some(cwd)),
                Some(PathBuf::from(r"C:\Users"))
            );
        }

        #[test]
        fn unc_paths_normalize_without_joining_cwd() {
            let cwd = Path::new("/work");
            assert_eq!(
                parse_launch_path(&os(&["mopper", r"\\server\share"]), Some(cwd)),
                Some(PathBuf::from(r"\\server\share"))
            );
            assert_eq!(
                parse_launch_path(&os(&["mopper", r"\\server\share\"]), Some(cwd)),
                Some(PathBuf::from(r"\\server\share"))
            );
            assert_eq!(
                parse_launch_path(&os(&["mopper", r"\\server\share\dir\"]), Some(cwd)),
                Some(PathBuf::from(r"\\server\share\dir"))
            );
            assert_eq!(
                parse_launch_path(&os(&["mopper", r"\\?\UNC\server\share\"]), Some(cwd)),
                Some(PathBuf::from(r"\\server\share"))
            );
        }

        #[test]
        fn relative_paths_resolve_against_cwd_without_canonicalizing() {
            let cwd = Path::new("/work/base");
            assert_eq!(
                parse_launch_path(&os(&["mopper", "."]), Some(cwd)),
                Some(PathBuf::from("/work/base"))
            );
            assert_eq!(
                parse_launch_path(&os(&["mopper", "sub/folder/"]), Some(cwd)),
                Some(PathBuf::from("/work/base/sub/folder"))
            );
            assert_eq!(
                parse_launch_path(&os(&["mopper", "./sub/folder"]), Some(cwd)),
                Some(PathBuf::from("/work/base/sub/folder"))
            );
            // `..` is preserved so the inspector's own validation rejects it honestly.
            let parent = parse_launch_path(&os(&["mopper", "../other"]), Some(cwd))
                .expect("relative parent path should resolve");
            assert!(
                parent
                    .components()
                    .any(|c| matches!(c, std::path::Component::ParentDir)),
                "parent traversal must be preserved for inspector validation: {parent:?}"
            );
        }

        #[test]
        fn multiple_dropped_items_open_first_and_ignore_rest() {
            let cwd = Path::new("/work");
            assert_eq!(
                parse_launch_path(
                    &os(&["mopper", r"C:\First\", r"C:\Second", r"D:\Third"]),
                    Some(cwd)
                ),
                Some(PathBuf::from(r"C:\First"))
            );
        }

        #[cfg(unix)]
        #[test]
        fn non_utf8_os_argument_does_not_panic() {
            use std::os::unix::ffi::OsStrExt;
            let bad = OsString::from(std::ffi::OsStr::from_bytes(b"/tmp/dir-\xff-name"));
            let args = vec![OsString::from("mopper"), bad];
            assert!(parse_launch_path(&args, Some(Path::new("/work"))).is_some());
        }
    }
}
