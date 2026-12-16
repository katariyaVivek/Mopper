//! `mopper --report <file>`: run the same scan without a window and write
//! timings and findings to a text file. Used for performance measurements on
//! real PCs (docs/performance.md) and for smoke tests.

use crate::model::*;
use crate::platform;
use crate::scanner;
use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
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
                timeline.push(format!("{:>5.1} s  phase: {p}", start.elapsed().as_secs_f32()));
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
            ScanEvent::DriveDone { drive, seconds, files, dirs, bytes, unreadable, denied } => {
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
            ScanEvent::Unlisted(u) => unlisted = u,
            ScanEvent::Done => break,
            _ => {}
        }
    }
    let mut s = String::new();
    let _ = writeln!(s, "Mopper {} scan report", env!("CARGO_PKG_VERSION"));
    let _ = writeln!(s, "First finding: {:.3} s", first.map(|d| d.as_secs_f32()).unwrap_or(f32::NAN));
    let _ = writeln!(s, "Total: {:.2} s", start.elapsed().as_secs_f32());
    let _ = writeln!(s, "Peak memory seen: {}", fmt_bytes(peak_mem));
    let _ = writeln!(s, "Installed programs read: {apps}");
    let _ = writeln!(
        s,
        "Settings: {} threads, {} priority, drives: {}",
        tune.threads,
        tune.mode.name(),
        if tune.drives.is_empty() { "all internal".to_string() } else { tune.drives.join(",") }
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
    append_drives(&mut s, &drives, &unlisted);
    let _ = writeln!(s, "\nDrive walks:");
    for l in drive_lines {
        let _ = writeln!(s, "  {l}");
    }
    let _ = writeln!(s, "\nTimeline (files counted during each drive walk):");
    for l in timeline {
        let _ = writeln!(s, "  {l}");
    }
    append_findings(&mut s, &findings);
    write_new(Path::new(out_path), &s)
}

/// Formats an in-memory scan snapshot (drives, unlisted folders, and findings)
/// as a plain-text report for UI export.
pub fn format_snapshot(drives: &[Drive], unlisted: &[(&str, PathBuf)], findings: &[Finding]) -> String {
    let mut s = String::new();
    let _ = writeln!(s, "Mopper {} scan report", env!("CARGO_PKG_VERSION"));
    append_drives(&mut s, drives, unlisted);
    append_findings(&mut s, findings);
    s
}

fn append_drives(s: &mut String, drives: &[Drive], unlisted: &[(&str, PathBuf)]) {
    let _ = writeln!(s, "\nDrives:");
    for d in drives {
        // Only internal drives are read without asking (decision 7); the
        // report never opts in, so other drives show volume details only.
        let bin = if d.kind == DriveKind::Internal { fmt_bytes(d.recycle_bin) } else { "not read (not scanned)".into() };
        // What Windows said about the bus, so a real USB, Thunderbolt or
        // FireWire drive's classification can be checked from the report.
        let how = match (d.bus, d.hotplug) {
            (None, None) => String::new(),
            (b, hp) => format!(" ({}, {})", crate::platform::bus_name(b), match hp {
                Some(true) => "can be unplugged while running",
                Some(false) => "can't be unplugged while running",
                None => "unplug answer not reported",
            }),
        };
        let wait = if d.kind == DriveKind::Internal { "" } else { ", waits until you click Scan" };
        let _ = writeln!(s, "  {} {:?}{how}{wait} {} total, {} free, Recycle Bin {}", d.root.display(), d.kind, fmt_bytes(d.total), fmt_bytes(d.free), bin);
    }
    if !unlisted.is_empty() {
        let _ = writeln!(s, "\nNot read (on no drive listed above, e.g. a network share without a drive letter):");
        for (name, p) in unlisted {
            let _ = writeln!(s, "  {name}: {}", p.display());
        }
    }
}

fn append_findings(s: &mut String, findings: &[Finding]) {
    for g in [Group::CachesTemp, Group::Leftovers] {
        let list: Vec<&Finding> = findings.iter().filter(|f| f.group == g).collect();
        let total: u64 = list.iter().map(|f| f.reclaimable()).sum();
        let _ = writeln!(s, "\n{:?}: {} in {} findings", g, fmt_bytes(total), list.len());
        for f in list {
            let _ = writeln!(s, "  {:>10}  {:?}  {}  [{}]", fmt_bytes(f.reclaimable()), f.confidence, f.title, f.app);
            for p in &f.paths {
                let _ = writeln!(s, "              {}", p.display());
            }
            for p in &f.personal {
                let _ = writeln!(s, "              keeps {} ({}) at {}", fmt_bytes(p.bytes), p.label, p.path.display());
            }
        }
    }
}

/// Writes the report to a file that must not exist yet: Mopper never replaces
/// an existing file (decision 22).
pub fn write_new(out_path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(out_path)?;
    f.write_all(text.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_overwrites() {
        let p = std::env::temp_dir().join(format!("mopper-report-{}.txt", std::process::id()));
        let _ = std::fs::remove_file(&p);
        write_new(&p, "first").unwrap();
        let err = write_new(&p, "second").unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "first");
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn formats_snapshot_with_drives_unlisted_and_findings() {
        let drives = vec![
            Drive {
                root: PathBuf::from(r"C:\"),
                label: "Windows".into(),
                kind: DriveKind::Internal,
                total: 256 << 30,
                free: 84 << 30,
                recycle_bin: 12 << 20,
                bus: Some(crate::platform::bus::NVME),
                hotplug: Some(false),
            },
            Drive {
                root: PathBuf::from(r"E:\"),
                label: "USB".into(),
                kind: DriveKind::Removable,
                total: 64 << 30,
                free: 32 << 30,
                recycle_bin: 0,
                bus: Some(crate::platform::bus::USB),
                hotplug: Some(true),
            },
        ];
        let unlisted = vec![("AppData\\Roaming", PathBuf::from(r"\\server\share\Roaming"))];
        let findings = vec![
            Finding {
                group: Group::CachesTemp,
                confidence: Confidence::Verified,
                action: Action::DeleteNow,
                title: "Google Chrome cache".into(),
                app: "Google Chrome".into(),
                bytes: 500 << 20,
                files: 1200,
                newest: 0,
                paths: vec![PathBuf::from(r"C:\Users\Alex\AppData\Local\Google\Chrome\Cache")],
                consequence: "Safe to remove.".into(),
                evidence: vec![],
                preselect: true,
                rebuilt: true,
                personal: vec![],
                inside: vec![],
                unreadable: 0,
                denied: vec![],
                exclude: vec![],
                rule: None,
                scope: Scope::default(),
                seen: vec![],
                measured_at: 0,
                left_by: None,
            },
            Finding {
                group: Group::Leftovers,
                confidence: Confidence::Possible,
                action: Action::Recycle,
                title: "OldGame".into(),
                app: "OldGame".into(),
                bytes: 120 << 20,
                files: 40,
                newest: 0,
                paths: vec![PathBuf::from(r"C:\Users\Alex\AppData\Roaming\OldGame")],
                consequence: "No installed app matched.".into(),
                evidence: vec![],
                preselect: false,
                rebuilt: false,
                personal: vec![PersonalData {
                    label: "Saved games".into(),
                    path: PathBuf::from(r"C:\Users\Alex\AppData\Roaming\OldGame\Saves"),
                    bytes: 20 << 20,
                }],
                inside: vec![],
                unreadable: 0,
                denied: vec![],
                exclude: vec![],
                rule: None,
                scope: Scope::default(),
                seen: vec![],
                measured_at: 0,
                left_by: None,
            },
        ];

        let text = format_snapshot(&drives, &unlisted, &findings);
        assert!(text.starts_with(&format!("Mopper {} scan report\n", env!("CARGO_PKG_VERSION"))));
        assert!(text.contains(r"C:\ Internal (NVMe, can't be unplugged while running)"), "{text}");
        assert!(text.contains(r"E:\ Removable (USB, can be unplugged while running), waits until you click Scan"), "{text}");
        assert!(text.contains(r"AppData\Roaming: \\server\share\Roaming"), "{text}");
        assert!(text.contains("CachesTemp: 500 MB in 1 findings"), "{text}");
        assert!(text.contains(r"C:\Users\Alex\AppData\Local\Google\Chrome\Cache"), "{text}");
        assert!(text.contains("Leftovers: 100 MB in 1 findings"), "{text}");
        assert!(text.contains(r"keeps 20.0 MB (Saved games) at C:\Users\Alex\AppData\Roaming\OldGame\Saves"), "{text}");
    }
}
