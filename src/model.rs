//! Shared data types passed between the scanner and the UI.

use std::path::PathBuf;

/// The two fixed overview groups (decision 12C).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Group {
    CachesTemp,
    Leftovers,
}

/// How sure Mopper is about what a finding is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Confidence {
    /// A documented location an app uses for disposable data.
    Verified,
    /// A name-based or layout-based guess Mopper could not confirm.
    Possible,
}

/// What cleanup would do with the item once cleanup is enabled (decision 10B).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Verified, rebuildable data: deleted immediately after confirmation.
    DeleteNow,
    /// Everything else: sent to the Recycle Bin.
    Recycle,
}

/// Data inside a finding that Mopper keeps by default (decision 13B).
#[derive(Clone, Debug)]
pub struct PersonalData {
    pub label: String,
    pub path: PathBuf,
    pub bytes: u64,
}

#[derive(Clone, Debug)]
pub struct Finding {
    pub group: Group,
    pub title: String,
    pub app: String,
    pub paths: Vec<PathBuf>,
    pub bytes: u64,
    pub files: u64,
    pub newest: u64,
    pub confidence: Confidence,
    pub action: Action,
    /// Plain-English consequence of removing this. Shown first (decision 8B).
    pub consequence: String,
    /// Why Mopper believes the consequence. Shown second (decision 8A).
    pub evidence: Vec<String>,
    pub personal: Vec<PersonalData>,
    /// Largest things directly inside, for the small "inside" bar.
    pub inside: Vec<(String, u64)>,
    /// Verified but still left unticked, e.g. crash dumps someone may need.
    pub preselect: bool,
    /// The owning app or Windows recreates this data on its own. False for
    /// things that are simply not needed (crash dumps, old reports, temp files).
    pub rebuilt: bool,
    /// The catalog rule that produced it (`rules::RULES`), if any.
    pub rule: Option<&'static str>,
    /// What inside `paths` was measured. Cleanup applies the same scope again
    /// at the moment of cleaning, so it never reaches files outside it.
    pub scope: Scope,
    /// For scopes that name files (`Scope::only_files`): each file the scan
    /// measured, with its size then. Cleanup deletes only files with these
    /// names, and only while they are no bigger, so it never deletes more
    /// bytes than were shown. It goes by name and size, not by version: a
    /// file replaced under the same name and no bigger is deleted.
    pub seen: Vec<(String, u64)>,
    /// Unix time (seconds) just before the scan began measuring this
    /// finding. Cleanup of whole folders only touches files created and last
    /// changed before it, and never more bytes in total than `bytes`.
    pub measured_at: u64,
    /// Folders inside that couldn't be listed. Non-zero means `bytes` is a
    /// lower bound ("at least").
    pub unreadable: u32,
    /// Folders inside `paths` that cleanup leaves alone: caches inside a
    /// leftover that have a row of their own. Personal data (`personal`) is
    /// left alone too.
    pub exclude: Vec<PathBuf>,
    /// Folders inside that Windows refused to list at all (access denied),
    /// which *Retry as administrator* can measure (decision 20).
    pub denied: Vec<PathBuf>,
    /// A leftover of the app you uninstalled with Mopper (decision 27): its
    /// name, for the row's words. None for everything a scan finds.
    pub left_by: Option<String>,
}

/// The part of a finding's folders that was measured.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Scope {
    /// Only files older than this many days (0 = all).
    pub min_age_days: u32,
    /// Only files directly in the folder matching these name prefixes
    /// (see `rules::covers`); empty = the whole folder.
    pub only_files: &'static [&'static str],
}

impl Scope {
    /// Unix timestamp cutoff for `min_age_days` relative to `now` (0 = no age limit).
    pub fn cutoff_at(self, now: u64) -> u64 {
        if self.min_age_days == 0 {
            0
        } else {
            now.saturating_sub(self.min_age_days as u64 * 86_400)
        }
    }

    /// Unix timestamp cutoff for `min_age_days` relative to now (0 = no age limit).
    pub fn cutoff(self) -> u64 {
        self.cutoff_at(now_unix())
    }
}

impl Finding {
    /// This build can clean it: it comes from a rule this build cleans
    /// (`Rule::may_clean`), with the disposition that rule allows.
    pub fn cleanable(&self) -> bool {
        self.rule
            .and_then(crate::rules::by_id)
            .is_some_and(|r| r.may_clean() && r.action() == self.action)
    }
    /// Why Mopper doesn't clean this, when its rule holds it back (e.g. only
    /// an administrator can, or owner approval is still off). Such a row has
    /// no checkbox.
    pub fn hold(&self) -> Option<&'static str> {
        self.rule
            .and_then(crate::rules::by_id)
            .filter(|r| !r.may_clean())
            .map(|r| r.hold)
            .filter(|h| !h.is_empty())
    }
    /// Can be ticked: everything except what Mopper never cleans. A row a
    /// later build will clean can be ticked to preview it (decision 14).
    pub fn selectable(&self) -> bool {
        self.hold().is_none()
    }
    /// Ticked when found: verified, recommended, and not something Mopper
    /// never cleans.
    pub fn default_selected(&self) -> bool {
        self.confidence == Confidence::Verified && self.preselect && self.selectable()
    }
    /// Bytes cleanup would touch, excluding personal data Mopper keeps.
    pub fn reclaimable(&self) -> u64 {
        let kept: u64 = self.personal.iter().map(|p| p.bytes).sum();
        self.bytes.saturating_sub(kept)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(windows), allow(dead_code))]
pub enum DriveKind {
    Internal,
    Removable,
    Network,
    Other,
}

#[derive(Clone, Debug)]
pub struct Drive {
    /// Root path, e.g. `C:\`.
    pub root: PathBuf,
    pub label: String,
    pub kind: DriveKind,
    pub total: u64,
    pub free: u64,
    pub recycle_bin: u64,
    /// For drives Windows calls fixed: the bus it reported
    /// (`STORAGE_BUS_TYPE`) and whether the device can be unplugged while
    /// running. `None` when Windows didn't say, or for other drives.
    pub bus: Option<i32>,
    pub hotplug: Option<bool>,
}

/// A folder in the size tree. Small children are folded into `other_bytes`
/// so the tree stays tiny even on drives with millions of files.
#[derive(Clone, Debug, Default)]
pub struct DirNode {
    pub name: String,
    pub bytes: u64,
    pub files: u64,
    /// Cloud-only placeholder files inside this subtree (not stored on this PC).
    pub cloud_files: u64,
    /// Online logical bytes of cloud-only placeholders inside this subtree (0 B on this PC).
    pub cloud_bytes: u64,
    /// Newest modification time inside, as Unix seconds.
    pub newest: u64,
    pub children: Vec<DirNode>,
    /// Bytes in files directly here and in folded small subfolders.
    pub other_bytes: u64,
    /// This folder itself could not be fully listed.
    pub denied: bool,
    /// Folders in this subtree (this one included) that could not be fully
    /// listed. Non-zero means `bytes` is a lower bound.
    pub unreadable: u32,
}

impl DirNode {
    pub fn child(&self, name: &str) -> Option<&DirNode> {
        self.children
            .iter()
            .find(|c| c.name.eq_ignore_ascii_case(name))
    }
}

/// Messages from the scanner thread to the UI.
#[derive(Debug)]
pub enum ScanEvent {
    /// Resolved known folders for this scan pass (including shell-resolved
    /// personal folders on Windows).
    KnownDirs(Box<crate::platform::KnownDirs>),
    Drives(Vec<Drive>),
    Phase(String),
    Finding(Box<Finding>),
    /// A completed top-level folder of a drive (index into the drive list).
    DriveChild {
        drive: usize,
        node: DirNode,
    },
    /// Files sitting directly in the drive root, e.g. pagefile.sys.
    DriveRootFiles {
        drive: usize,
        files: Vec<(String, u64)>,
        bytes: u64,
    },
    /// Counts are carried here because the shared counters are reset as
    /// soon as the next drive starts.
    /// `denied`: folders Windows refused to list at all (access denied), for
    /// *Retry as administrator*.
    DriveDone {
        drive: usize,
        seconds: f32,
        files: u64,
        dirs: u64,
        bytes: u64,
        unreadable: u64,
        denied: Vec<std::path::PathBuf>,
    },
    /// The drive's root folder could not be read (e.g. unplugged or access
    /// denied). Sent instead of `DriveDone`.
    DriveFailed {
        drive: usize,
        reason: crate::errors::UserError,
    },
    InstalledApps(Vec<crate::platform::InstalledApp>),
    /// A drive's Recycle Bin, measured asynchronously for internal drives
    /// and on opt-in for removable drives.
    RecycleBin {
        drive: usize,
        bytes: u64,
    },
    /// Volume details for a drive whose volume queries were deferred until
    /// opt-in (mapped network drives).
    DriveInfo {
        drive: usize,
        label: String,
        total: u64,
        free: u64,
    },
    /// Refreshed free space (and optional Recycle Bin size) for an
    /// already-scanned drive after a single-drive tree rescan.
    DriveSpace {
        drive: usize,
        free: u64,
        recycle_bin: Option<u64>,
    },
    /// Known folders on none of the listed drives (e.g. a `\\server\share`
    /// path). Mopper never reads them; the window says so.
    Unlisted(Vec<(&'static str, std::path::PathBuf)>),
    /// The initial automatic scan pass completed.
    Done,
    /// The initial automatic scan pass stopped early at the user's request.
    Stopped,
    /// A per-drive scan (`Command::ScanDrive`) finished.
    DriveScanDone {
        drive: usize,
    },
    /// A per-drive scan (`Command::ScanDrive`) stopped early at the user's request.
    DriveScanStopped {
        drive: usize,
    },
    /// *Scan again* has started: everything sent before this belongs to the
    /// previous scan.
    Restarted,
}

/// Append `fmt_bytes(b)` directly into `out` without an intermediate allocation.
pub fn write_bytes(out: &mut String, b: u64) {
    write_size_with(out, b, ' ');
}

/// A size as Windows writes it: three significant digits ("452 MB",
/// "12.0 GB", "1.50 KB", "0.98 TB"), rounded before the precision is chosen
/// so 99.99 GB reads "100 GB", not "100.0 GB". For text files and logs; the
/// window uses `amount`.
pub fn fmt_bytes(b: u64) -> String {
    let mut out = String::with_capacity(12);
    write_bytes(&mut out, b);
    out
}

/// `fmt_bytes` for the window: a no-break space keeps the number and unit
/// on one line wherever text wraps.
pub fn amount(b: u64) -> String {
    let mut out = String::with_capacity(13);
    write_size_with(&mut out, b, '\u{a0}');
    out
}

fn write_size_with(out: &mut String, b: u64, sep: char) {
    use std::fmt::Write;
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    if b < 1000 {
        let _ = write!(out, "{b}{sep}B");
        return;
    }
    let mut v = b as f64;
    let mut u = 0;
    // Promote once it would round to four digits ("1000 GB").
    while v >= 999.5 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if v >= 99.95 {
        let _ = write!(out, "{v:.0}{sep}{}", UNITS[u]);
    } else if v >= 9.995 {
        let _ = write!(out, "{v:.1}{sep}{}", UNITS[u]);
    } else {
        let _ = write!(out, "{v:.2}{sep}{}", UNITS[u]);
    }
}

/// Append `fmt_count(n)` directly into `out` without an intermediate allocation.
pub fn write_count(out: &mut String, mut n: u64) {
    if n == 0 {
        out.push('0');
        return;
    }
    // u64::MAX is 20 digits + 6 commas = 26 ASCII bytes.
    let mut buf = [0u8; 26];
    let mut idx = buf.len();
    let mut digits = 0usize;
    while n > 0 {
        if digits > 0 && digits.is_multiple_of(3) {
            idx -= 1;
            buf[idx] = b',';
        }
        idx -= 1;
        buf[idx] = b'0' + (n % 10) as u8;
        n /= 10;
        digits += 1;
    }
    if let Ok(s) = std::str::from_utf8(&buf[idx..]) {
        out.push_str(s);
    }
}

pub fn fmt_count(n: u64) -> String {
    let mut out = String::with_capacity(26);
    write_count(&mut out, n);
    out
}

/// Current Unix time in seconds (0 if the system clock is before the epoch).
pub fn now_unix() -> u64 {
    unix_secs(Ok(std::time::SystemTime::now()))
}

/// Unix time in seconds from a `SystemTime` result (0 on error or before the epoch).
pub fn unix_secs(t: std::io::Result<std::time::SystemTime>) -> u64 {
    t.ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs())
}

/// "3 days ago", "14 months ago" etc. from Unix seconds relative to `now`.
pub fn fmt_age_at(unix: u64, now: u64) -> String {
    if unix == 0 {
        return "unknown".into();
    }
    let d = now.saturating_sub(unix);
    let day = 86_400;
    match d {
        x if x < 3600 => "within the last hour".into(),
        x if x < 7200 => "an hour ago".into(),
        x if x < day => format!("{} hours ago", x / 3600),
        x if x < 2 * day => "yesterday".into(),
        x if x < 60 * day => format!("{} days ago", x / day),
        x if x < 730 * day => format!("{} months ago", x / (30 * day)),
        x => format!("{} years ago", x / (365 * day)),
    }
}

/// "3 days ago", "14 months ago" etc. from Unix seconds.
pub fn fmt_age(unix: u64) -> String {
    fmt_age_at(unix, now_unix())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn formats() {
        assert_eq!(fmt_bytes(512), "512 B");
        assert_eq!(fmt_bytes(12 * 1024 * 1024 * 1024), "12.0 GB");
        assert_eq!(fmt_bytes(1536), "1.50 KB");
        assert_eq!(fmt_bytes(999), "999 B");
        assert_eq!(fmt_bytes(1000), "0.98 KB");
        let gb = 1024u64 * 1024 * 1024;
        // Rounded first: never "100.0", "10.00" or "1000".
        assert_eq!(fmt_bytes(gb * 9999 / 100), "100 GB");
        assert_eq!(fmt_bytes(gb * 9999 / 1000), "10.0 GB");
        assert_eq!(fmt_bytes(gb * 9997 / 10), "0.98 TB");
        assert_eq!(fmt_bytes(gb * 999), "999 GB");
        assert_eq!(fmt_bytes(u64::MAX), "16777216 TB");
        assert_eq!(amount(452 * 1024 * 1024), "452\u{a0}MB");
        assert_eq!(fmt_count(1234567), "1,234,567");
        assert_eq!(fmt_count(12), "12");
    }

    #[test]
    fn streaming_write_bytes_and_write_count_match_allocating_helpers() {
        let gb = 1024u64 * 1024 * 1024;
        for b in [
            0,
            1,
            512,
            999,
            1000,
            1536,
            gb * 9999 / 100,
            gb * 9999 / 1000,
            gb * 9997 / 10,
            gb * 999,
            u64::MAX,
        ] {
            let mut buf = String::from("size=");
            write_bytes(&mut buf, b);
            assert_eq!(buf, format!("size={}", fmt_bytes(b)));
        }

        let count_cases = [
            (0u64, "0"),
            (1, "1"),
            (12, "12"),
            (999, "999"),
            (1_000, "1,000"),
            (999_999, "999,999"),
            (1_000_000, "1,000,000"),
            (1_234_567, "1,234,567"),
            (u64::MAX, "18,446,744,073,709,551,615"),
        ];
        for (n, expected) in count_cases {
            let mut buf = String::from("n=");
            write_count(&mut buf, n);
            assert_eq!(buf, format!("n={expected}"));
            assert_eq!(fmt_count(n), expected);
        }
    }

    #[test]
    fn scope_cutoff_at_handles_zero_normal_and_overflow() {
        let day = 86_400;
        let zero = Scope {
            min_age_days: 0,
            only_files: &[],
        };
        assert_eq!(zero.cutoff_at(0), 0);
        assert_eq!(zero.cutoff_at(10 * day), 0);

        let seven = Scope {
            min_age_days: 7,
            only_files: &[],
        };
        assert_eq!(seven.cutoff_at(10 * day), 3 * day);
        assert_eq!(seven.cutoff_at(7 * day), 0);
        assert_eq!(seven.cutoff_at(3 * day), 0);

        let huge = Scope {
            min_age_days: u32::MAX,
            only_files: &[],
        };
        let span = u32::MAX as u64 * day;
        assert_eq!(huge.cutoff_at(span + 42), 42);
        assert_eq!(huge.cutoff_at(10 * day), 0);
    }

    #[test]
    fn unix_secs_handles_errors_epoch_and_pre_epoch() {
        use std::time::{Duration, UNIX_EPOCH};

        assert_eq!(unix_secs(Err(std::io::Error::other("unreadable"))), 0);
        assert_eq!(unix_secs(Ok(UNIX_EPOCH)), 0);
        assert_eq!(
            unix_secs(Ok(UNIX_EPOCH + Duration::from_secs(12_345))),
            12_345
        );
        if let Some(before) = UNIX_EPOCH.checked_sub(Duration::from_secs(10)) {
            assert_eq!(unix_secs(Ok(before)), 0);
        }
    }

    #[test]
    fn fmt_age_at_formats_all_buckets_deterministically() {
        let day = 86_400;
        let now = 2_000_000_000u64;
        assert_eq!(fmt_age_at(0, now), "unknown");
        assert_eq!(fmt_age_at(now + 500, now), "within the last hour");
        assert_eq!(fmt_age_at(now - 3599, now), "within the last hour");
        assert_eq!(fmt_age_at(now - 3600, now), "an hour ago");
        assert_eq!(fmt_age_at(now - 7199, now), "an hour ago");
        assert_eq!(fmt_age_at(now - 7200, now), "2 hours ago");
        assert_eq!(fmt_age_at(now - (day - 1), now), "23 hours ago");
        assert_eq!(fmt_age_at(now - day, now), "yesterday");
        assert_eq!(fmt_age_at(now - (2 * day - 1), now), "yesterday");
        assert_eq!(fmt_age_at(now - 2 * day, now), "2 days ago");
        assert_eq!(fmt_age_at(now - 59 * day, now), "59 days ago");
        assert_eq!(fmt_age_at(now - 60 * day, now), "2 months ago");
        assert_eq!(fmt_age_at(now - 729 * day, now), "24 months ago");
        assert_eq!(fmt_age_at(now - 730 * day, now), "2 years ago");
    }
}
