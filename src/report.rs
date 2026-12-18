//! `mopper --report <file>`: run the same scan without a window and write
//! timings and findings to a text file. Used for performance measurements on
//! real PCs (docs/performance.md) and for smoke tests.

use crate::model::*;
use crate::platform;
use crate::scanner;
use std::fmt::Write;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub fn run(out_path: &str) -> std::io::Result<()> {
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
            ScanEvent::DriveDone {
                drive,
                seconds,
                files,
                dirs,
                bytes,
                unreadable,
                denied,
            } => {
                drive_lines.push(format!(
                    "{}  {:.2} s  {} files  {} folders  {}  ({} folders not readable, {} of them access denied)",
                    drives.get(drive).map(|d| d.root.display().to_string()).unwrap_or_default(),
                    seconds,
                    fmt_count(files),
                    fmt_count(dirs),
                    fmt_bytes(bytes),
                    unreadable,
                    denied.len(),
                ));
            }
            ScanEvent::DriveFailed { drive, reason } => {
                drive_lines.push(format!(
                    "{}  failed: {reason}",
                    drives
                        .get(drive)
                        .map(|d| d.root.display().to_string())
                        .unwrap_or_default(),
                ));
            }
            ScanEvent::Unlisted(u) => unlisted = u,
            ScanEvent::Done | ScanEvent::Stopped => break,
            _ => {}
        }
    }
    let mut s = String::new();
    let _ = writeln!(s, "Mopper {} scan report", env!("CARGO_PKG_VERSION"));
    let _ = writeln!(
        s,
        "First finding: {:.3} s",
        first.map(|d| d.as_secs_f32()).unwrap_or(f32::NAN)
    );
    let _ = writeln!(s, "Total: {:.2} s", start.elapsed().as_secs_f32());
    let _ = writeln!(s, "Peak memory seen: {}", fmt_bytes(peak_mem));
    let _ = writeln!(s, "Installed programs read: {apps}");
    let _ = writeln!(
        s,
        "Settings: {} threads, {} priority, drives: {}",
        tune.threads,
        tune.mode.name(),
        if tune.drives.is_empty() {
            "all internal".to_string()
        } else {
            tune.drives.join(",")
        }
    );
    let ps = &crate::pace::STATS;
    let secs = |a: &std::sync::atomic::AtomicU64| a.load(Relaxed) as f32 / 1000.0;
    let _ = writeln!(
        s,
        "Pace: full speed {:.1} s, slowed for input {:.1} s, slowed for disk writes {:.1} s, forced background {:.1} s, {} switches; other programs' writes peaked at {}/s{}",
        secs(&ps.fast_ms),
        secs(&ps.input_ms),
        secs(&ps.disk_ms),
        secs(&ps.forced_ms),
        ps.switches.load(Relaxed),
        fmt_bytes(ps.writes_peak.load(Relaxed)),
        if ps.writes_known.load(Relaxed) { "" } else { " (not measurable here)" },
    );
    let _ = writeln!(s, "\nDrives:");
    for d in &drives {
        let _ = writeln!(s, "  {}", format_drive_line(d));
    }
    if !unlisted.is_empty() {
        let _ = writeln!(
            s,
            "\nNot read (on no drive listed above, e.g. a network share without a drive letter):"
        );
        for (name, p) in &unlisted {
            let _ = writeln!(s, "  {name}: {}", p.display());
        }
    }
    let _ = writeln!(s, "\nDrive walks:");
    for l in drive_lines {
        let _ = writeln!(s, "  {l}");
    }
    let _ = writeln!(s, "\nTimeline (files counted during each drive walk):");
    for l in timeline {
        let _ = writeln!(s, "  {l}");
    }
    for g in [Group::CachesTemp, Group::Leftovers] {
        let list: Vec<&Finding> = findings.iter().filter(|f| f.group == g).collect();
        let total: u64 = list.iter().map(|f| f.reclaimable()).sum();
        let _ = writeln!(
            s,
            "\n{:?}: {} in {} findings",
            g,
            fmt_bytes(total),
            list.len()
        );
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
    write_new(out_path, &s)
}

/// Format one line under `Drives:` in the scan report.
fn format_drive_line(d: &Drive) -> String {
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
    if d.total == 0 && d.kind == DriveKind::Network {
        format!(
            "{} {:?}{how}{wait}, space not read (not scanned), Recycle Bin {bin}",
            d.root.display(),
            d.kind,
        )
    } else {
        format!(
            "{} {:?}{how}{wait} {} total, {} free, Recycle Bin {bin}",
            d.root.display(),
            d.kind,
            fmt_bytes(d.total),
            fmt_bytes(d.free),
        )
    }
}

/// Writes the report to a file that must not exist yet: the report is the one
/// file Mopper writes, and it never replaces anything (decision 22).
fn write_new(out_path: &str, text: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(out_path)?;
    f.write_all(text.as_bytes())
}

#[cfg(test)]
mod tests {
    #[test]
    fn never_overwrites() {
        let p = std::env::temp_dir().join(format!("mopper-report-{}.txt", std::process::id()));
        let _ = std::fs::remove_file(&p);
        let path = p.to_str().unwrap();
        super::write_new(path, "first").unwrap();
        let err = super::write_new(path, "second").unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "first");
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn format_drive_line_marks_unscanned_network_space_not_read() {
        use crate::model::{Drive, DriveKind};
        use std::path::PathBuf;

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
        let line = super::format_drive_line(&net);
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
        let line = super::format_drive_line(&internal);
        assert!(line.contains("total"), "{line}");
        assert!(line.contains("free"), "{line}");
        assert!(line.contains("Recycle Bin 256 MB"), "{line}");
    }
}
