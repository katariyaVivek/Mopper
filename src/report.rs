//! `mopper --report <file>`: run the same scan without a window and write
//! timings and summary metrics to a text file. Used for performance
//! measurements on real PCs (docs/performance.md) and for smoke tests.
//!
//! Default reports omit individual findings, finding paths, kept personal-data
//! paths, and raw unlisted UNC/network paths so reports can be shared safely.
//! Pass `--include-paths` to opt in to full local paths (with a privacy
//! warning banner at the top of the report).

use crate::model::*;
use crate::platform::{self, KnownDirs};
use crate::scanner;
use std::fmt::Write;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
use std::time::{Duration, Instant};

const REDACTED_PATH: &str = "<redacted-path>";
const INCLUDE_PATHS_WARNING: &str = "WARNING: This report includes full local file paths and personal folder names.\nDo not share this file publicly without reviewing or redacting it first.";

struct PaceSnapshot {
    fast_ms: u64,
    input_ms: u64,
    disk_ms: u64,
    forced_ms: u64,
    switches: u64,
    writes_peak: u64,
    writes_known: bool,
}

impl PaceSnapshot {
    fn from_global() -> Self {
        let ps = &crate::pace::STATS;
        Self {
            fast_ms: ps.fast_ms.load(Relaxed),
            input_ms: ps.input_ms.load(Relaxed),
            disk_ms: ps.disk_ms.load(Relaxed),
            forced_ms: ps.forced_ms.load(Relaxed),
            switches: ps.switches.load(Relaxed),
            writes_peak: ps.writes_peak.load(Relaxed),
            writes_known: ps.writes_known.load(Relaxed),
        }
    }
}

struct ReportData {
    first_finding: Option<Duration>,
    total: Duration,
    peak_mem: u64,
    apps: usize,
    tune: scanner::Tuning,
    pace: PaceSnapshot,
    drives: Vec<Drive>,
    unlisted: Vec<(&'static str, PathBuf)>,
    drive_lines: Vec<String>,
    timeline: Vec<String>,
    findings: Vec<Finding>,
}

pub fn run(out_path: &str, include_paths: bool) -> std::io::Result<()> {
    // Validate and atomically create the target file before starting the scan
    // so existing-file (decision 22) or unwritable-path errors fail immediately.
    let mut out_file = open_new(out_path)?;
    let mut dirs = KnownDirs::from_env_vars();
    let start = *crate::STARTED.get_or_init(Instant::now);
    let scan = scanner::start(Arc::new(|| {}));
    let mut first = None;
    let mut findings: Vec<Finding> = Vec::new();
    let mut drives: Vec<Drive> = Vec::new();
    let mut drive_lines = Vec::new();
    let mut apps = 0;
    let mut unlisted = Vec::new();
    let mut peak_mem = 0;
    let tune = scanner::Tuning::from_env();
    // A line every 5 s shows stalls (e.g. another app holding the disk).
    let mut timeline = Vec::new();
    let mut phase = String::from("Starting");
    let mut next_tick = Duration::from_secs(5);
    let mut last_files = 0u64;
    loop {
        let e = match scan.events.recv_timeout(Duration::from_millis(250)) {
            Ok(e) => Some(e),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => None,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        };
        peak_mem = peak_mem.max(platform::memory_used());
        if start.elapsed() >= next_tick {
            let c = &scan.progress.counters;
            let files = c.files.load(Relaxed);
            timeline.push(format!(
                "{:>5} s  {:>10} files  {:>8} folders  +{:>7} files/5s  {:>9}  {:<6}  {phase}",
                next_tick.as_secs(),
                fmt_count(files),
                fmt_count(c.dirs.load(Relaxed)),
                fmt_count(files.saturating_sub(last_files)),
                fmt_bytes(platform::memory_used()),
                ["fast", "input", "disk", "forced"][crate::pace::reason().min(3) as usize],
            ));
            last_files = files;
            next_tick += Duration::from_secs(5);
        }
        let Some(e) = e else { continue };
        match e {
            ScanEvent::Phase(p) => {
                timeline.push(format!(
                    "{:>5.1} s  phase: {p}",
                    start.elapsed().as_secs_f32()
                ));
                phase = p;
                last_files = 0;
            }
            ScanEvent::KnownDirs(d) => dirs = *d,
            ScanEvent::Drives(d) => drives = d,
            ScanEvent::Finding(f) => {
                first.get_or_insert(start.elapsed());
                findings.push(*f);
            }
            ScanEvent::InstalledApps(a) => apps = a.len(),
            ScanEvent::RecycleBin { drive, bytes } => {
                if let Some(d) = drives.get_mut(drive) {
                    d.recycle_bin = bytes;
                }
            }
            ScanEvent::DriveInfo {
                drive,
                label,
                total,
                free,
            } => {
                if let Some(d) = drives.get_mut(drive) {
                    d.label = label;
                    d.total = total;
                    d.free = free;
                }
            }
            ScanEvent::DriveSpace {
                drive,
                free,
                recycle_bin,
            } => {
                if let Some(d) = drives.get_mut(drive) {
                    d.free = free;
                    if let Some(bytes) = recycle_bin {
                        d.recycle_bin = bytes;
                    }
                }
            }
            ScanEvent::DriveDone {
                drive,
                seconds,
                files,
                dirs: dir_count,
                bytes,
                unreadable,
                denied,
            } => {
                let root = drives
                    .get(drive)
                    .map(|d| format_root(&d.root, &dirs, include_paths))
                    .unwrap_or_default();
                drive_lines.push(format!(
                    "{root}  {seconds:.2} s  {} files  {} folders  {}  ({unreadable} folders not readable, {} of them access denied)",
                    fmt_count(files),
                    fmt_count(dir_count),
                    fmt_bytes(bytes),
                    denied.len(),
                ));
            }
            ScanEvent::DriveFailed { drive, reason } => {
                let root = drives
                    .get(drive)
                    .map(|d| format_root(&d.root, &dirs, include_paths))
                    .unwrap_or_default();
                // The report is for diagnosing: keep Windows' own words too.
                match reason.technical() {
                    Some(tech) => drive_lines.push(format!("{root}  failed: {reason} ({tech})")),
                    None => drive_lines.push(format!("{root}  failed: {reason}")),
                }
            }
            ScanEvent::Unlisted(u) => unlisted = u,
            ScanEvent::Done | ScanEvent::Stopped => break,
            _ => {}
        }
    }
    let data = ReportData {
        first_finding: first,
        total: start.elapsed(),
        peak_mem,
        apps,
        tune,
        pace: PaceSnapshot::from_global(),
        drives,
        unlisted,
        drive_lines,
        timeline,
        findings,
    };
    let text = format_report(&data, &dirs, include_paths);
    out_file.write_all(text.as_bytes())
}

fn format_root(root: &std::path::Path, dirs: &KnownDirs, include_paths: bool) -> String {
    if include_paths {
        root.display().to_string()
    } else {
        dirs.redact_path(root)
    }
}

fn format_report(data: &ReportData, dirs: &KnownDirs, include_paths: bool) -> String {
    let mut s = String::new();
    if include_paths {
        let _ = writeln!(s, "{INCLUDE_PATHS_WARNING}\n");
    }
    let _ = writeln!(s, "Mopper {} scan report", env!("CARGO_PKG_VERSION"));
    let _ = writeln!(
        s,
        "First finding: {:.3} s",
        data.first_finding
            .map(|d| d.as_secs_f32())
            .unwrap_or(f32::NAN)
    );
    let _ = writeln!(s, "Total: {:.2} s", data.total.as_secs_f32());
    let _ = writeln!(s, "Peak memory seen: {}", fmt_bytes(data.peak_mem));
    let _ = writeln!(s, "Installed programs read: {}", data.apps);
    let _ = writeln!(
        s,
        "Settings: {} threads, {} priority, drives: {}",
        data.tune.threads,
        data.tune.mode.name(),
        if data.tune.drives.is_empty() {
            "all internal".to_string()
        } else {
            data.tune.drives.join(",")
        }
    );
    let ps = &data.pace;
    let secs = |ms: u64| ms as f32 / 1000.0;
    let _ = writeln!(
        s,
        "Pace: full speed {:.1} s, slowed for input {:.1} s, slowed for disk writes {:.1} s, forced background {:.1} s, {} switches; other programs' writes peaked at {}/s{}",
        secs(ps.fast_ms),
        secs(ps.input_ms),
        secs(ps.disk_ms),
        secs(ps.forced_ms),
        ps.switches,
        fmt_bytes(ps.writes_peak),
        if ps.writes_known { "" } else { " (not measurable here)" },
    );
    let _ = writeln!(s, "\nDrives:");
    for d in &data.drives {
        let _ = writeln!(s, "  {}", format_drive_line(d, dirs, include_paths));
    }
    if !data.unlisted.is_empty() {
        let _ = writeln!(
            s,
            "\nNot read (on no drive listed above, e.g. a network share without a drive letter):"
        );
        for (name, p) in &data.unlisted {
            if include_paths {
                let _ = writeln!(s, "  {name}: {}", p.display());
            } else {
                let _ = writeln!(s, "  {name}: {REDACTED_PATH}");
            }
        }
    }
    let _ = writeln!(s, "\nDrive walks:");
    for l in &data.drive_lines {
        let _ = writeln!(s, "  {l}");
    }
    let _ = writeln!(s, "\nTimeline (files counted during each drive walk):");
    for l in &data.timeline {
        let _ = writeln!(s, "  {l}");
    }
    for g in [Group::CachesTemp, Group::Leftovers] {
        let list: Vec<&Finding> = data.findings.iter().filter(|f| f.group == g).collect();
        let total: u64 = list.iter().map(|f| f.reclaimable()).sum();
        let _ = writeln!(
            s,
            "\n{:?}: {} in {} findings",
            g,
            fmt_bytes(total),
            list.len()
        );
        if !include_paths {
            continue;
        }
        for f in list {
            let _ = writeln!(
                s,
                "  {:>10}  {:?}  {}  [{}]",
                fmt_bytes(f.reclaimable()),
                f.confidence,
                f.title,
                f.app
            );
            for p in &f.paths {
                let _ = writeln!(s, "              {}", p.display());
            }
            for p in &f.personal {
                let _ = writeln!(
                    s,
                    "              keeps {} ({}) at {}",
                    fmt_bytes(p.bytes),
                    p.label,
                    p.path.display()
                );
            }
        }
    }
    s
}

/// Format one line under `Drives:` in the scan report.
fn format_drive_line(d: &Drive, dirs: &KnownDirs, include_paths: bool) -> String {
    // Only internal drives are read without asking (decision 7); the
    // report never opts in, so other drives show volume details only,
    // and network drives defer volume queries until opt-in.
    let bin = if d.kind == DriveKind::Internal {
        fmt_bytes(d.recycle_bin)
    } else {
        "not read (not scanned)".into()
    };
    // What Windows said about the bus, so a real USB, Thunderbolt or
    // FireWire drive's classification can be checked from the report.
    let how = match (d.bus, d.hotplug) {
        (None, None) => String::new(),
        (b, hp) => format!(
            " ({}, {})",
            crate::platform::bus_name(b),
            match hp {
                Some(true) => "can be unplugged while running",
                Some(false) => "can't be unplugged while running",
                None => "unplug answer not reported",
            }
        ),
    };
    let wait = if d.kind == DriveKind::Internal {
        ""
    } else {
        ", waits until you click Scan"
    };
    let root = format_root(&d.root, dirs, include_paths);
    if d.total == 0 && d.kind == DriveKind::Network {
        format!(
            "{root} {:?}{how}{wait}, space not read (not scanned), Recycle Bin {bin}",
            d.kind,
        )
    } else {
        format!(
            "{root} {:?}{how}{wait} {} total, {} free, Recycle Bin {bin}",
            d.kind,
            fmt_bytes(d.total),
            fmt_bytes(d.free),
        )
    }
}

/// Opens a new report file that must not exist yet: the report is the one
/// file Mopper writes, and it never replaces anything (decision 22).
fn open_new(out_path: &str) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(out_path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn sample_dirs() -> KnownDirs {
        KnownDirs {
            local_appdata: Some(PathBuf::from(r"C:\Users\alice\AppData\Local")),
            locallow_appdata: Some(PathBuf::from(r"C:\Users\alice\AppData\LocalLow")),
            appdata: Some(PathBuf::from(r"C:\Users\alice\AppData\Roaming")),
            programdata: Some(PathBuf::from(r"C:\ProgramData")),
            program_files: Some(PathBuf::from(r"C:\Program Files")),
            program_files_x86: Some(PathBuf::from(r"C:\Program Files (x86)")),
            windir: Some(PathBuf::from(r"C:\Windows")),
            temp: Some(PathBuf::from(r"C:\Users\alice\AppData\Local\Temp")),
            userprofile: Some(PathBuf::from(r"C:\Users\alice")),
            ..Default::default()
        }
    }

    fn sample_report_data() -> ReportData {
        ReportData {
            first_finding: Some(Duration::from_millis(250)),
            total: Duration::from_secs(12),
            peak_mem: 42 * 1024 * 1024,
            apps: 85,
            tune: scanner::Tuning {
                threads: 4,
                mode: crate::pace::Mode::Adaptive,
                drives: vec!["C".into()],
            },
            pace: PaceSnapshot {
                fast_ms: 9500,
                input_ms: 1200,
                disk_ms: 800,
                forced_ms: 500,
                switches: 3,
                writes_peak: 1024 * 1024,
                writes_known: true,
            },
            drives: vec![Drive {
                root: PathBuf::from(r"C:\"),
                label: "Windows".into(),
                kind: DriveKind::Internal,
                total: 500 * 1024 * 1024 * 1024,
                free: 200 * 1024 * 1024 * 1024,
                recycle_bin: 10 * 1024 * 1024,
                bus: Some(17),
                hotplug: Some(false),
            }],
            unlisted: vec![(
                "AppData\\Roaming",
                PathBuf::from(r"\\fileserver\profiles\alice\AppData\Roaming"),
            )],
            drive_lines: vec![
                r"C:\  10.50 s  120,000 files  15,000 folders  300.0 GB  (2 folders not readable, 1 of them access denied)".into(),
            ],
            timeline: vec![
                "  0.2 s  phase: Scanning C:\\".into(),
                "    5 s      60,000 files     7,500 folders  + 60,000 files/5s    38.0 MB  fast    Scanning C:\\".into(),
            ],
            findings: vec![
                Finding {
                    group: Group::CachesTemp,
                    title: "Chrome cache".into(),
                    app: "Google Chrome".into(),
                    paths: vec![PathBuf::from(
                        r"C:\Users\alice\AppData\Local\Google\Chrome\User Data\Default\Cache",
                    )],
                    bytes: 150 * 1024 * 1024,
                    files: 1200,
                    newest: 0,
                    confidence: Confidence::Verified,
                    action: Action::DeleteNow,
                    consequence: String::new(),
                    evidence: vec![],
                    personal: vec![],
                    inside: vec![],
                    preselect: true,
                    rebuilt: true,
                    rule: None,
                    scope: Scope::default(),
                    seen: vec![],
                    measured_at: 0,
                    unreadable: 0,
                    exclude: vec![],
                    denied: vec![],
                    left_by: None,
                },
                Finding {
                    group: Group::Leftovers,
                    title: "OldApp".into(),
                    app: "OldApp".into(),
                    paths: vec![PathBuf::from(r"C:\Users\alice\AppData\Roaming\OldApp")],
                    bytes: 80 * 1024 * 1024,
                    files: 50,
                    newest: 0,
                    confidence: Confidence::Possible,
                    action: Action::Recycle,
                    consequence: String::new(),
                    evidence: vec![],
                    personal: vec![PersonalData {
                        label: "Saves".into(),
                        path: PathBuf::from(r"C:\Users\alice\AppData\Roaming\OldApp\Saves"),
                        bytes: 20 * 1024 * 1024,
                    }],
                    inside: vec![],
                    preselect: false,
                    rebuilt: false,
                    rule: None,
                    scope: Scope::default(),
                    seen: vec![],
                    measured_at: 0,
                    unreadable: 0,
                    exclude: vec![],
                    denied: vec![],
                    left_by: None,
                },
            ],
        }
    }

    #[test]
    fn never_overwrites() {
        let p = std::env::temp_dir().join(format!("mopper-report-{}.txt", std::process::id()));
        let _ = std::fs::remove_file(&p);
        let path = p.to_str().unwrap();
        let mut f = super::open_new(path).unwrap();
        f.write_all(b"first").unwrap();
        drop(f);
        let err = super::open_new(path).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "first");
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn format_drive_line_marks_unscanned_network_space_not_read() {
        let dirs = sample_dirs();
        let net = Drive {
            root: PathBuf::from(r"Z:\"),
            label: String::new(),
            kind: DriveKind::Network,
            total: 0,
            free: 0,
            recycle_bin: 0,
            bus: None,
            hotplug: None,
        };
        let line = super::format_drive_line(&net, &dirs, false);
        assert!(line.contains("space not read (not scanned)"), "{line}");
        assert!(
            line.contains("Recycle Bin not read (not scanned)"),
            "{line}"
        );
        assert!(!line.contains("0 B total"), "{line}");
        assert!(!line.contains("0 B free"), "{line}");

        let internal = Drive {
            root: PathBuf::from(r"C:\"),
            label: "Windows".into(),
            kind: DriveKind::Internal,
            total: 500_000_000_000,
            free: 120_000_000_000,
            recycle_bin: 256 * 1024 * 1024,
            bus: None,
            hotplug: None,
        };
        let line = super::format_drive_line(&internal, &dirs, false);
        assert!(line.contains("total"), "{line}");
        assert!(line.contains("free"), "{line}");
        assert!(line.contains("Recycle Bin 256 MB"), "{line}");
    }

    #[test]
    fn run_rejects_existing_file_before_scanning() {
        let p =
            std::env::temp_dir().join(format!("mopper-report-existing-{}.txt", std::process::id()));
        let _ = std::fs::remove_file(&p);
        std::fs::write(&p, "keep-me").unwrap();
        let path = p.to_str().unwrap();

        let err = super::run(path, false).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "keep-me");
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn run_rejects_unwritable_path_before_scanning() {
        let p = std::env::temp_dir()
            .join(format!("mopper-missing-dir-{}", std::process::id()))
            .join("report.txt");
        let err = super::run(p.to_str().unwrap(), false).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
    }

    #[test]
    fn default_report_redacts_paths_and_omits_findings() {
        let out = format_report(&sample_report_data(), &sample_dirs(), false);

        // Header, timings, pace, drives, drive walks, timeline, and category totals remain intact.
        assert!(out.starts_with(&format!(
            "Mopper {} scan report\n",
            env!("CARGO_PKG_VERSION")
        )));
        assert!(out.contains("First finding: 0.250 s"));
        assert!(out.contains("Total: 12.00 s"));
        assert!(out.contains("Peak memory seen:"));
        assert!(out.contains("Installed programs read: 85"));
        assert!(out.contains("Settings: 4 threads, adaptive priority, drives: C"));
        assert!(out.contains("Pace: full speed 9.5 s"));
        assert!(out.contains("\nDrives:\n  C:\\ Internal"));
        assert!(out.contains("\nDrive walks:\n  C:\\  10.50 s"));
        assert!(out.contains("\nTimeline (files counted during each drive walk):"));
        assert!(out.contains("AppData\\Roaming: <redacted-path>"));
        assert!(out.contains("\nCachesTemp: ") && out.contains(" in 1 findings"));
        assert!(out.contains("\nLeftovers: ") && out.contains(" in 1 findings"));

        // No warning banner, no usernames, no profile paths, no UNC shares, no finding/personal path lines.
        assert!(!out.contains("WARNING:"));
        assert!(!out.contains("alice"));
        assert!(!out.contains(r"C:\Users"));
        assert!(!out.contains(r"\\fileserver"));
        assert!(!out.contains("Chrome cache"));
        assert!(!out.contains("OldApp"));
        assert!(!out.contains("keeps "));
    }

    #[test]
    fn include_paths_report_adds_warning_and_full_paths() {
        let out = format_report(&sample_report_data(), &sample_dirs(), true);

        assert!(out.starts_with(INCLUDE_PATHS_WARNING));
        assert!(out.contains(r"AppData\Roaming: \\fileserver\profiles\alice\AppData\Roaming"));
        assert!(out.contains("Chrome cache  [Google Chrome]"));
        assert!(out.contains(r"C:\Users\alice\AppData\Local\Google\Chrome\User Data\Default\Cache"));
        assert!(out.contains("OldApp  [OldApp]"));
        assert!(out.contains(r"C:\Users\alice\AppData\Roaming\OldApp"));
        assert!(
            out.contains(r"keeps ")
                && out.contains(r"at C:\Users\alice\AppData\Roaming\OldApp\Saves")
        );
    }

    #[test]
    fn known_dirs_redact_path_scrubs_prefixes() {
        let dirs = sample_dirs();

        // Longest-prefix-first matching.
        assert_eq!(
            dirs.redact_path(Path::new(r"C:\Users\alice\AppData\Local\Temp\crash.dmp")),
            r"%TEMP%\crash.dmp"
        );
        assert_eq!(
            dirs.redact_path(Path::new(r"C:\Users\alice\AppData\Local\Google\Chrome")),
            r"%LOCALAPPDATA%\Google\Chrome"
        );
        assert_eq!(
            dirs.redact_path(Path::new(r"C:\Users\alice\AppData\LocalLow\Unity")),
            r"%LOCALAPPDATALOW%\Unity"
        );
        assert_eq!(
            dirs.redact_path(Path::new(r"C:\Users\alice\AppData\Roaming\Code")),
            r"%APPDATA%\Code"
        );
        assert_eq!(
            dirs.redact_path(Path::new(r"C:\Users\alice\Documents\notes.txt")),
            r"%USERPROFILE%\Documents\notes.txt"
        );
        assert_eq!(
            dirs.redact_path(Path::new(r"C:\Users\alice")),
            "%USERPROFILE%"
        );

        // Case-insensitive and forward-slash tolerant.
        assert_eq!(
            dirs.redact_path(Path::new("c:/users/ALICE/appdata/local/Foo")),
            "%LOCALAPPDATA%/Foo"
        );

        // Whole path-segment boundary: "alice2" must not match "alice".
        assert_eq!(
            dirs.redact_path(Path::new(r"C:\Users\alice2\Documents")),
            r"C:\Users\alice2\Documents"
        );

        // Unmatched UNC paths are redacted; drive roots stay intact.
        assert_eq!(
            dirs.redact_path(Path::new(r"\\fileserver\share\alice\AppData")),
            "<redacted-path>"
        );
        assert_eq!(dirs.redact_path(Path::new(r"C:\")), r"C:\");
    }
}
