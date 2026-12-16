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

impl Finding {
    /// This build can clean it: it comes from a rule this build cleans
    /// (`Rule::may_clean`), with the disposition that rule allows.
    pub fn cleanable(&self) -> bool {
        self.rule.and_then(crate::rules::by_id).is_some_and(|r| r.may_clean() && r.action() == self.action)
    }
    /// Why Mopper never cleans this, when its rule says so (e.g. only an
    /// administrator can). Such a row has no checkbox.
    pub fn hold(&self) -> Option<&'static str> {
        self.rule.and_then(crate::rules::by_id).map(|r| r.hold).filter(|h| !h.is_empty())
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
    /// Bytes of cloud-only placeholders (e.g. OneDrive files not on this PC).
    pub cloud_bytes: u64,
    /// Newest modification time inside, as Unix seconds.
    pub newest: u64,
    pub children: Vec<DirNode>,
    /// Bytes in files directly here and in folded small subfolders.
    pub other_bytes: u64,
    /// Largest files directly in this folder.
    pub big_files: Vec<(String, u64)>,
    /// This folder itself could not be fully listed.
    pub denied: bool,
    /// Folders in this subtree (this one included) that could not be fully
    /// listed. Non-zero means `bytes` is a lower bound.
    pub unreadable: u32,
}

impl DirNode {
    pub fn child(&self, name: &str) -> Option<&DirNode> {
        self.children.iter().find(|c| c.name.eq_ignore_ascii_case(name))
    }
}

/// Messages from the scanner thread to the UI.
#[derive(Debug)]
pub enum ScanEvent {
    Drives(Vec<Drive>),
    Phase(String),
    Finding(Finding),
    /// A completed top-level folder of a drive (index into the drive list).
    DriveChild { drive: usize, node: DirNode },
    /// Files sitting directly in the drive root, e.g. pagefile.sys.
    DriveRootFiles { drive: usize, files: Vec<(String, u64)>, bytes: u64 },
    /// Counts are carried here because the shared counters are reset as
    /// soon as the next drive starts.
    /// `denied`: folders Windows refused to list at all (access denied), for
    /// *Retry as administrator*.
    DriveDone { drive: usize, seconds: f32, files: u64, dirs: u64, bytes: u64, unreadable: u64, denied: Vec<std::path::PathBuf> },
    /// The drive's root folder could not be read (e.g. unplugged or access
    /// denied). Sent instead of `DriveDone`.
    DriveFailed { drive: usize, reason: String },
    InstalledApps(Vec<crate::platform::InstalledApp>),
    /// A drive's Recycle Bin, measured once the user opted in to the drive.
    RecycleBin { drive: usize, bytes: u64 },
    /// Known folders on none of the listed drives (e.g. a `\\server\share`
    /// path). Mopper never reads them; the window says so.
    Unlisted(Vec<(&'static str, std::path::PathBuf)>),
    Done,
    /// *Scan again* has started: everything sent before this belongs to the
    /// previous scan.
    Restarted,
}

/// A size as Windows writes it: three significant digits ("452 MB",
/// "12.0 GB", "1.50 KB", "0.98 TB"), rounded before the precision is chosen
/// so 99.99 GB reads "100 GB", not "100.0 GB". For text files and logs; the
/// window uses `amount`.
pub fn fmt_bytes(b: u64) -> String {
    size_with(b, ' ')
}

/// `fmt_bytes` for the window: a no-break space keeps the number and unit
/// on one line wherever text wraps.
pub fn amount(b: u64) -> String {
    size_with(b, '\u{a0}')
}

fn size_with(b: u64, sep: char) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    if b < 1000 {
        return format!("{b}{sep}B");
    }
    let mut v = b as f64;
    let mut u = 0;
    // Promote once it would round to four digits ("1000 GB").
    while v >= 999.5 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if v >= 99.95 {
        format!("{v:.0}{sep}{}", UNITS[u])
    } else if v >= 9.995 {
        format!("{v:.1}{sep}{}", UNITS[u])
    } else {
        format!("{v:.2}{sep}{}", UNITS[u])
    }
}

pub fn fmt_count(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// "3 days ago", "14 months ago" etc. from Unix seconds.
pub fn fmt_age(unix: u64) -> String {
    if unix == 0 {
        return "unknown".into();
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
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
}
